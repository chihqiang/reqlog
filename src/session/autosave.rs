use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result};

use crate::config::AccessMode;
use crate::record::Record;
use crate::session::{AutosaveCommand, RuntimeMessages};
use crate::storage::session::{compact_session_file, session_record_line};

const QUEUE_CAPACITY: usize = 64;

/// 用于停止后台自动保存线程的句柄。
pub struct AutosaveHandle {
    sender: SyncSender<AutosaveCommand>,
    join: Option<JoinHandle<()>>,
}

impl AutosaveHandle {
    /// 为指定会话文件启动后台写入器。
    pub fn start(path: PathBuf, mode: AccessMode, messages: RuntimeMessages) -> io::Result<Self> {
        let (sender, receiver) = sync_channel(QUEUE_CAPACITY);
        let join = thread::Builder::new()
            .name("reqlog-autosave".to_owned())
            .spawn(move || run_writer(path, mode, receiver, messages))?;
        Ok(Self {
            sender,
            join: Some(join),
        })
    }

    /// 返回一个可交给实时会话的发送端。
    pub fn sender(&self) -> SyncSender<AutosaveCommand> {
        self.sender.clone()
    }

    /// 停止并等待写入器线程结束，同时处理已排队的命令。
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if self.join.is_none() {
            return;
        }
        let _ = self.sender.send(AutosaveCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AutosaveHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 后台自动保存线程的主循环：处理追加、重置和停止命令，将快照写入会话文件。
///
/// 写入失败后暂停后续快照并通过 `RuntimeMessages` 上报错误，直到收到重置命令。
fn run_writer(
    path: PathBuf,
    mode: AccessMode,
    receiver: Receiver<AutosaveCommand>,
    messages: RuntimeMessages,
) {
    let mut file: Option<File> = None;
    let mut write_failed = false;

    while let Ok(command) = receiver.recv() {
        match command {
            AutosaveCommand::Append(record) => {
                if write_failed {
                    continue;
                }
                if let Err(error) = append_snapshot(&path, &mut file, &record) {
                    write_failed = true;
                    file = None;
                    messages.push(format!(
                        "Auto-save failed; further snapshots are paused until the session is cleared: {error:#}"
                    ));
                }
            }
            AutosaveCommand::Reset => {
                file = None;
                match compact_session_file(&path, mode, &[]) {
                    Ok(()) => {
                        write_failed = false;
                    }
                    Err(error) => {
                        write_failed = true;
                        messages.push(format!(
                            "Auto-save reset failed; snapshots remain paused: {error:#}"
                        ));
                    }
                }
            }
            AutosaveCommand::Shutdown => break,
        }
    }
}

/// 必要时打开会话文件句柄，追加一行记录快照并立即 flush。
fn append_snapshot(path: &std::path::Path, file: &mut Option<File>, record: &Record) -> Result<()> {
    if file.is_none() {
        *file = Some(
            OpenOptions::new()
                .append(true)
                .open(path)
                .with_context(|| format!("failed to open {}", path.display()))?,
        );
    }
    let line = session_record_line(record).context("failed to serialize record")?;
    let Some(file) = file.as_mut() else {
        anyhow::bail!("auto-save file handle was not opened");
    };
    file.write_all(line.as_bytes())
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.write_all(b"\n")
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.flush()
        .with_context(|| format!("failed to flush {}", path.display()))?;
    Ok(())
}
