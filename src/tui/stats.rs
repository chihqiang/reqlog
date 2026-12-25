use std::collections::HashMap;
use std::sync::Arc;

use crate::defs::limits::{SLOW_REQUEST_MS, VERY_SLOW_REQUEST_MS};
use crate::record::{RecordState, RecordSummary};

/// 单个主机的聚合统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostStats {
    /// 主机名；记录缺少主机时为空字符串对应的 `(unknown)`。
    pub(crate) host: String,
    /// 该主机的记录总数。
    pub(crate) count: usize,
    /// 错误状态记录数。
    pub(crate) errors: usize,
    /// 耗时达到慢请求阈值的记录数。
    pub(crate) slow: usize,
    /// 已知响应体字节数总和。
    pub(crate) response_bytes: u64,
}

/// 当前会话的汇总统计。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SessionStats {
    /// 记录总数。
    pub(crate) total: usize,
    /// 已完成记录数。
    pub(crate) completed: usize,
    /// 进行中记录数。
    pub(crate) pending: usize,
    /// 错误记录数。
    pub(crate) errors: usize,
    /// 耗时达到 [`SLOW_REQUEST_MS`] 的记录数。
    pub(crate) slow: usize,
    /// 耗时达到 [`VERY_SLOW_REQUEST_MS`] 的记录数。
    pub(crate) very_slow: usize,
    /// 已知响应体字节数总和。
    pub(crate) response_bytes: u64,
    /// 按记录数降序排列的主机统计。
    pub(crate) hosts: Vec<HostStats>,
}

impl SessionStats {
    /// 从共享摘要快照计算统计信息，并按记录数、响应字节数和主机名排序聚合结果。
    pub(crate) fn from_summaries(summaries: &[Arc<RecordSummary>]) -> Self {
        let mut stats = Self::default();
        let mut host_index = HashMap::new();
        for summary in summaries {
            stats.total += 1;
            match summary.state {
                RecordState::Completed => stats.completed += 1,
                RecordState::Pending => stats.pending += 1,
                RecordState::Error => stats.errors += 1,
            }
            if let Some(duration) = summary.duration_ms {
                if duration >= SLOW_REQUEST_MS {
                    stats.slow += 1;
                }
                if duration >= VERY_SLOW_REQUEST_MS {
                    stats.very_slow += 1;
                }
            }
            let response_bytes = summary.response_size.unwrap_or(0);
            stats.response_bytes = stats.response_bytes.saturating_add(response_bytes);
            let host = if summary.host.is_empty() {
                "(unknown)"
            } else {
                summary.host.as_str()
            };
            let index = match host_index.get(host) {
                Some(&index) => index,
                None => {
                    let index = stats.hosts.len();
                    stats.hosts.push(HostStats {
                        host: host.to_owned(),
                        count: 0,
                        errors: 0,
                        slow: 0,
                        response_bytes: 0,
                    });
                    host_index.insert(host.to_owned(), index);
                    index
                }
            };
            let entry = &mut stats.hosts[index];
            entry.count += 1;
            if summary.state == RecordState::Error {
                entry.errors += 1;
            }
            if summary
                .duration_ms
                .is_some_and(|duration| duration >= SLOW_REQUEST_MS)
            {
                entry.slow += 1;
            }
            entry.response_bytes = entry.response_bytes.saturating_add(response_bytes);
        }
        stats.hosts.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then_with(|| right.response_bytes.cmp(&left.response_bytes))
                .then_with(|| left.host.cmp(&right.host))
        });
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defs::ContentKind;
    use crate::record::{ConnectionType, RecordSummary};

    fn summary(
        host: &str,
        state: RecordState,
        duration_ms: Option<u64>,
        response_size: Option<u64>,
    ) -> Arc<RecordSummary> {
        Arc::new(RecordSummary {
            id: format!("{host}-{state:?}-{duration_ms:?}"),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            method: "GET".to_owned(),
            target: format!("{host}/"),
            host: host.to_owned(),
            url: format!("http://{host}/"),
            status: Some(200),
            state,
            connection_type: ConnectionType::Http,
            content_kind: ContentKind::Unknown,
            duration_ms,
            response_size,
        })
    }

    #[test]
    fn aggregates_counts_sizes_and_hosts() {
        let summaries = vec![
            summary("a.example", RecordState::Completed, Some(100), Some(1000)),
            summary("b.example", RecordState::Completed, Some(600), Some(2000)),
            summary("a.example", RecordState::Error, Some(2_200), None),
            summary("a.example", RecordState::Pending, None, Some(500)),
            summary("", RecordState::Completed, Some(500), Some(10)),
        ];

        let stats = SessionStats::from_summaries(&summaries);

        assert_eq!(stats.total, 5);
        assert_eq!(stats.completed, 3);
        assert_eq!(stats.pending, 1);
        assert_eq!(stats.errors, 1);
        assert_eq!(stats.slow, 3);
        assert_eq!(stats.very_slow, 1);
        assert_eq!(stats.response_bytes, 3_510);
        assert_eq!(stats.hosts.len(), 3);
        assert_eq!(stats.hosts[0].host, "a.example");
        assert_eq!(stats.hosts[0].count, 3);
        assert_eq!(stats.hosts[0].errors, 1);
        assert_eq!(stats.hosts[0].slow, 1);
        assert_eq!(stats.hosts[0].response_bytes, 1_500);
        assert_eq!(stats.hosts[1].host, "b.example");
        assert_eq!(stats.hosts[2].host, "(unknown)");
    }

    #[test]
    fn empty_session_has_zero_statistics() {
        let stats = SessionStats::from_summaries(&[]);
        assert_eq!(stats, SessionStats::default());
    }
}
