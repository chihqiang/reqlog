use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;

use crate::config::AccessMode;
use crate::proxy::upstream::UpstreamProxy;
use crate::storage::DataDir;
use crate::storage::session::resolve_load_session;

/// 发现数据目录后运行 `reqlog tui`，按需保存会话、串接上游代理或离线加载已有会话。
pub fn run_command(
    mode: AccessMode,
    save_session: bool,
    upstream: Option<String>,
    load_session: Option<PathBuf>,
) -> anyhow::Result<ExitCode> {
    if let Some(target) = load_session {
        if save_session || upstream.is_some() {
            anyhow::bail!("--load-session cannot be combined with --save-session or --upstream");
        }
        let path = if target.is_file() || target.is_absolute() || target.components().count() > 1 {
            target
        } else {
            let data_dir =
                DataDir::discover().context("unable to locate the reqlog data directory")?;
            resolve_load_session(&data_dir, &target)?
        };
        crate::tui::run_loaded(&path)?;
        return Ok(ExitCode::SUCCESS);
    }
    let data_dir = DataDir::discover().context("unable to locate the reqlog data directory")?;
    let upstream = upstream.as_deref().map(UpstreamProxy::parse).transpose()?;
    crate::tui::run(&data_dir, mode, save_session, upstream)?;
    Ok(ExitCode::SUCCESS)
}
