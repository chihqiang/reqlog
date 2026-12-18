#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![doc = env!("CARGO_PKG_DESCRIPTION")]

/// CA 与系统信任管理。
pub mod ca;
/// 命令行解析、命令分发与各命令实现。
pub mod cmd;
/// 内置默认值、模式、路径与校验。
pub mod config;
/// 正向/反向传输与捕获。
pub mod proxy;
/// 捕获记录模型。
pub mod record;
/// 实时状态与自动保存。
pub mod session;
/// 数据根目录、会话文件与文件辅助函数。
pub mod storage;
/// 终端界面。
pub mod tui;
