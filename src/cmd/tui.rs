use std::process::ExitCode;

use anyhow::Context;

use crate::config::AccessMode;
use crate::proxy::upstream::UpstreamProxy;
use crate::storage::DataDir;

/// 发现数据目录后运行 `reqlog tui`，并按需保存会话或串接上游代理。
pub fn run_command(
    mode: AccessMode,
    save_session: bool,
    upstream: Option<String>,
) -> anyhow::Result<ExitCode> {
    let data_dir = DataDir::discover().context("unable to locate the reqlog data directory")?;
    let upstream = upstream.as_deref().map(UpstreamProxy::parse).transpose()?;
    crate::tui::run(&data_dir, mode, save_session, upstream)?;
    Ok(ExitCode::SUCCESS)
}
