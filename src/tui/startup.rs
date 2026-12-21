use std::fs;
use std::net::SocketAddr;

use crate::ca;
use crate::ca::trust::{self, TrustState};
use crate::cmd::init;
use crate::config::{AccessMode, PROXY_DIRECTION, ProxyDirection};
use crate::session::RuntimeMessages;
use crate::session::autosave::AutosaveHandle;
use crate::storage::DataDir;
use crate::storage::session::{compact_session_file, new_session_id, session_file};

use super::error::TuiError;

#[derive(Debug)]
pub(crate) struct PreparedCa {
    pub(crate) certificate_pem: String,
    pub(crate) private_key_pem: String,
    pub(crate) fingerprint_sha256: String,
    pub(crate) generated: bool,
}

/// 确认当前数据目录已经初始化。
pub(crate) fn ensure_initialized(data_dir: &DataDir) -> Result<(), TuiError> {
    if data_dir.root().is_dir() {
        Ok(())
    } else {
        Err(TuiError::NotInitialized)
    }
}

/// 校验访问模式：系统模式不支持反向代理，并且当前仅在 macOS 上可用。
pub(crate) fn validate_mode(mode: AccessMode) -> Result<(), TuiError> {
    if mode != AccessMode::System {
        return Ok(());
    }
    if PROXY_DIRECTION == ProxyDirection::Reverse {
        return Err(TuiError::SystemModeUnavailable(
            "reverse direction is not supported in system mode".to_owned(),
        ));
    }
    if !cfg!(target_os = "macos") {
        return Err(TuiError::SystemModeUnavailable(
            "system mode is only supported on macOS".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn http3_listener_address(
    mode: AccessMode,
    direction: ProxyDirection,
    listen_addr: SocketAddr,
) -> Option<SocketAddr> {
    (mode == AccessMode::Ip && direction == ProxyDirection::Reverse).then_some(listen_addr)
}

/// 确保 CA 证书和私钥存在：两者都缺失时初始化，仅缺其一时报错，并校验证书指纹与私钥格式。
pub(crate) fn ensure_ca(data_dir: &DataDir) -> Result<PreparedCa, TuiError> {
    let certificate_path = data_dir.ca_certificate();
    let private_key_path = data_dir.ca_private_key();
    let certificate_exists = certificate_path.exists();
    let private_key_exists = private_key_path.exists();
    let generated = if !certificate_exists && !private_key_exists {
        init::initialize(data_dir, false)?;
        true
    } else if certificate_exists != private_key_exists {
        return Err(TuiError::Ca(
            "CA files are incomplete; run `reqlog init --renew-ca`".to_owned(),
        ));
    } else {
        false
    };

    let fingerprint_sha256 = ca::certificate_fingerprint_sha256(&certificate_path)
        .map_err(|error| TuiError::Ca(error.to_string()))?;
    let certificate_pem = fs::read_to_string(&certificate_path)
        .map_err(|error| TuiError::Ca(format!("failed to read CA certificate: {error}")))?;
    let private_key_pem = fs::read_to_string(&private_key_path)
        .map_err(|error| TuiError::Ca(format!("failed to read CA private key: {error}")))?;
    rcgen::KeyPair::from_pem(&private_key_pem)
        .map_err(|error| TuiError::Ca(format!("invalid CA private key: {error}")))?;

    Ok(PreparedCa {
        certificate_pem,
        private_key_pem,
        fingerprint_sha256,
        generated,
    })
}

pub(crate) struct StartedSession {
    pub(crate) id: String,
    pub(crate) handle: Option<AutosaveHandle>,
    pub(crate) warning: Option<String>,
}

/// 为新会话生成 ID，并按 `save_session` 创建自动保存文件与后台写入任务；失败时降级为禁用自动保存并返回警告。
pub(crate) fn start_session(
    data_dir: &DataDir,
    mode: AccessMode,
    save_session: bool,
    messages: &RuntimeMessages,
) -> StartedSession {
    let id = new_session_id();
    if !save_session {
        return StartedSession {
            id,
            handle: None,
            warning: None,
        };
    }
    if let Err(error) = data_dir.ensure_sessions_dir() {
        return StartedSession {
            id,
            handle: None,
            warning: Some(format!(
                "Auto-save is disabled; the sessions directory could not be created: {error}"
            )),
        };
    }

    let mut warnings = Vec::new();
    let path = session_file(data_dir, &id);
    let mut handle = None;
    if let Err(error) = compact_session_file(&path, mode, &[]) {
        warnings.push(format!(
            "Auto-save is disabled; the new session file could not be created: {error}"
        ));
    } else {
        match AutosaveHandle::start(path, mode, messages.clone()) {
            Ok(started) => handle = Some(started),
            Err(error) => {
                warnings.push(format!("Auto-save writer could not start: {error}"));
            }
        }
    }

    StartedSession {
        id,
        handle,
        warning: if warnings.is_empty() {
            None
        } else {
            Some(warnings.join(" "))
        },
    }
}

/// 检查当前 CA 的系统信任状态并生成提示；信任状态未知或检查失败时也会返回提示。
pub(crate) fn ca_trust_notice(data_dir: &DataDir) -> Option<String> {
    match trust::status(data_dir) {
        Ok(report) => {
            let mut notices = Vec::new();
            match report.state {
                TrustState::Trusted => {}
                TrustState::NotTrusted => notices.push(format!(
                    "The current CA is not trusted by the system; run `reqlog init` to install it, or import {} manually.",
                    report.certificate_path.display()
                )),
                TrustState::Unknown => notices.push(format!(
                    "The current CA trust state is unknown; run `reqlog init` to install it, or import {} if needed.",
                    report.certificate_path.display()
                )),
            }
            if let Some(warning) = report.warning {
                notices.push(warning);
            }
            if notices.is_empty() {
                None
            } else {
                Some(notices.join(" "))
            }
        }
        Err(error) => Some(format!("Could not check CA trust: {error}")),
    }
}
