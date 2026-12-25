use std::fmt;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// `reqlog tui` / `reqlog capture` 应运行哪个代理监听器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    /// 设置并恢复系统代理。
    #[default]
    #[value(help = "Set and restore the system proxy.")]
    System,
    /// 为某个应用或其他设备提供 IP 代理。
    #[value(help = "Expose an IP proxy for an app or another device.")]
    Ip,
}

impl AccessMode {
    /// 返回用于 CLI 帮助和会话文件名的小写标识符。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Ip => "ip",
        }
    }
}

impl fmt::Display for AccessMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}
