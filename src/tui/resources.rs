use std::time::Instant;

use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System,
};

use crate::defs::limits::RESOURCE_SAMPLE_INTERVAL;

/// 系统与当前 reqlog 进程的资源占用快照。
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ResourceStats {
    /// 是否成功获取系统信息。
    pub(crate) available: bool,
    /// 逻辑 CPU 数量。
    pub(crate) cpu_count: usize,
    /// CPU 使用率是否已完成至少两次采样（首次采样无法计算差值）。
    pub(crate) cpu_ready: bool,
    /// 系统整体 CPU 使用率（0–100）。
    pub(crate) system_cpu_percent: f32,
    /// 系统已使用内存字节数。
    pub(crate) system_memory_used_bytes: u64,
    /// 系统内存总字节数。
    pub(crate) system_memory_total_bytes: u64,
    /// 当前进程 PID。
    pub(crate) process_pid: Option<u32>,
    /// 当前进程 CPU 使用率（单核 100% 口径，可超过 100）。
    pub(crate) process_cpu_percent: f32,
    /// 当前进程 CPU 使用率（占全部逻辑 CPU 的 0–100 口径）。
    pub(crate) process_cpu_total_percent: f32,
    /// 当前进程常驻内存（RSS）字节数。
    pub(crate) process_memory_bytes: u64,
}

/// 低频采集系统与当前进程资源占用的监控器。
pub(crate) struct ResourceMonitor {
    system: Option<System>,
    pid: Option<Pid>,
    last_refresh: Instant,
    samples: u32,
    stats: ResourceStats,
}

impl ResourceMonitor {
    /// 创建监控器并立即采样一次，作为后续 CPU 使用率差值的基线。
    pub(crate) fn new() -> Self {
        let cpu_count = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1);
        let mut monitor = Self {
            system: System::new().ok(),
            pid: sysinfo::get_current_pid().ok(),
            last_refresh: Instant::now(),
            samples: 0,
            stats: ResourceStats {
                cpu_count,
                ..ResourceStats::default()
            },
        };
        monitor.refresh_now();
        monitor
    }

    /// 返回最近一次采样结果。
    pub(crate) fn stats(&self) -> &ResourceStats {
        &self.stats
    }

    /// 超过刷新间隔时重新采样；返回本次是否实际刷新。
    pub(crate) fn refresh(&mut self) -> bool {
        if self.last_refresh.elapsed() < RESOURCE_SAMPLE_INTERVAL {
            return false;
        }
        self.refresh_now();
        true
    }

    fn refresh_now(&mut self) {
        self.last_refresh = Instant::now();
        let Some(system) = self.system.as_mut() else {
            self.stats.available = false;
            self.stats.cpu_ready = false;
            return;
        };
        system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        system.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
        let total_memory = system.total_memory();
        let used_memory = system.used_memory().min(total_memory);
        let system_cpu_percent = sanitize_percent(system.global_cpu_usage()).min(100.0);
        let mut process_cpu_percent = 0.0;
        let mut process_memory_bytes = 0;
        let mut process_pid = None;
        if let Some(pid) = self.pid {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                false,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .without_tasks(),
            );
            if let Some(process) = system.process(pid) {
                process_cpu_percent = sanitize_percent(process.cpu_usage());
                process_memory_bytes = process.memory();
                process_pid = Some(pid.as_u32());
            }
        }
        let detected_cpus = system.cpus().len();
        let cpu_count = if detected_cpus > 0 {
            detected_cpus
        } else {
            self.stats.cpu_count.max(1)
        };
        let cpu_ready = self.samples > 0;
        self.samples = self.samples.saturating_add(1);
        let process_cpu_total_percent = (process_cpu_percent / cpu_count as f32).clamp(0.0, 100.0);
        self.stats = ResourceStats {
            available: true,
            cpu_count,
            cpu_ready,
            system_cpu_percent,
            system_memory_used_bytes: used_memory,
            system_memory_total_bytes: total_memory,
            process_pid,
            process_cpu_percent,
            process_cpu_total_percent,
            process_memory_bytes,
        };
    }
}

/// 返回 `part` 占 `whole` 的百分比；总量为 0 时返回 `None`。
pub(crate) fn percent(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then_some(part as f64 / whole as f64 * 100.0)
}

fn sanitize_percent(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_monitor_samples_current_process() {
        let monitor = ResourceMonitor::new();
        let stats = monitor.stats();

        assert!(stats.available);
        assert!(!stats.cpu_ready);
        assert!(stats.cpu_count >= 1);
        assert!(stats.system_memory_total_bytes > 0);
        assert!(stats.system_memory_used_bytes <= stats.system_memory_total_bytes);
        assert!(stats.process_pid.is_some());
        assert!(stats.process_memory_bytes > 0);
        assert!(stats.system_cpu_percent.is_finite());
        assert!(stats.process_cpu_percent.is_finite());
        assert!(stats.process_cpu_total_percent.is_finite());
    }

    #[test]
    fn percent_rejects_zero_total() {
        assert_eq!(percent(5, 0), None);
        assert_eq!(percent(5, 10), Some(50.0));
    }
}
