use std::io;
use std::net::SocketAddr;

use thiserror::Error;

use crate::cmd::init::InitError;
use crate::proxy::ProxyError;
use crate::proxy::system_proxy;

/// 可能导致 TUI 无法启动或运行的错误。
#[derive(Debug, Error)]
pub enum TuiError {
    /// 当前进程没有交互式终端。
    #[error("reqlog tui requires a TTY")]
    TtyRequired,
    /// 数据目录尚未初始化。
    #[error("reqlog is not initialized; run `reqlog init` first")]
    NotInitialized,
    /// 自动创建 CA 失败。
    #[error(transparent)]
    Init(#[from] InitError),
    /// 无法启动代理服务器。
    #[error(transparent)]
    Proxy(#[from] ProxyError),
    /// 无法管理系统代理。
    #[error(transparent)]
    SystemProxy(#[from] system_proxy::SystemProxyError),
    /// 当前接入模式或平台不支持系统模式。
    #[error("System mode is not available: {0}; use `--mode ip`")]
    SystemModeUnavailable(String),
    /// 所选的代理监听器已被占用。
    #[error(
        "Failed to bind {0}: address is already in use; close any other `reqlog tui` or proxy using this port"
    )]
    ListenerInUse(SocketAddr),
    /// 无法准备 CA。
    #[error("Failed to prepare the CA: {0}")]
    Ca(String),
    /// 无法加载保存的会话文件。
    #[error("Failed to load session file: {0}")]
    Session(String),
    /// 无法创建异步运行时。
    #[error("Failed to start the TUI runtime: {0}")]
    Runtime(String),
    /// 终端初始化失败。
    #[error("Failed to initialize the terminal: {0}")]
    Terminal(io::Error),
    /// 终端或事件 I/O 失败。
    #[error("TUI I/O failed: {0}")]
    Io(#[from] io::Error),
    /// 一项或多项清理操作失败。
    #[error("{0}")]
    Cleanup(String),
}
