use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Output;

use thiserror::Error;

use crate::ca::{self, CaError};
use crate::storage::DataDir;

mod linux;
mod macos;

/// 当前 CA 在本地系统信任库中的信任状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustState {
    /// 当前 CA 受本地系统信任。
    Trusted,
    /// 当前 CA 不受本地系统信任。
    NotTrusted,
    /// 无法确定信任状态。
    Unknown,
}

impl TrustState {
    /// 返回当前 CA 是否已确认受信任。
    pub const fn is_trusted(self) -> bool {
        matches!(self, Self::Trusted)
    }
}

impl fmt::Display for TrustState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Trusted => "trusted",
            Self::NotTrusted => "not trusted",
            Self::Unknown => "unknown",
        };
        formatter.write_str(label)
    }
}

/// CA 信任操作或状态检查的结果。
#[derive(Debug, Clone)]
pub struct TrustReport {
    /// 本次操作使用的 CA 证书路径。
    pub certificate_path: PathBuf,
    /// 该证书的 SHA-256 指纹。
    pub fingerprint_sha256: String,
    /// 当前系统信任状态。
    pub state: TrustState,
    /// 本次操作是否修改了系统信任。
    pub changed: bool,
    /// 可选的后端详情，例如无法确定信任状态的原因。
    pub detail: Option<String>,
    /// 关于可能仍受信任的旧 CA 的可选警告。
    pub warning: Option<String>,
}

/// CA 信任库操作返回的错误。
#[derive(Debug, Error)]
pub enum CaTrustError {
    /// 数据目录尚未初始化。
    #[error("reqlog is not initialized; run `reqlog init` first")]
    NotInitialized,
    /// 当前 CA 证书缺失。
    #[error("CA certificate is missing at {path}; run `reqlog init` first")]
    MissingCertificate {
        /// 缺失的证书路径。
        path: PathBuf,
    },
    /// 读取 CA 证书或计算其指纹失败。
    #[error("{0}; run `reqlog init` to restore the CA or `reqlog init --renew-ca` to rebuild it")]
    Certificate(#[from] CaError),
    /// 平台操作失败，且提供了手动步骤。
    #[error("{operation} failed: {detail}\n\nManual steps:\n{manual}")]
    OperationFailed {
        /// 人类可读的操作名称。
        operation: &'static str,
        /// 底层失败详情。
        detail: String,
        /// 完成该操作的手动说明。
        manual: String,
    },
}

struct TrustContext {
    certificate_path: PathBuf,
    fingerprint_sha256: String,
}

struct CheckResult {
    state: TrustState,
    detail: Option<String>,
}

trait Backend {
    fn check(&self, certificate: &Path, fingerprint: &str) -> CheckResult;
    fn install(&self, certificate: &Path) -> Result<(), String>;
    fn uninstall(&self, certificate: &Path, fingerprint: &str) -> Result<(), String>;
    /// 移除可能残留但没有信任设置的证书对象。
    fn cleanup_certificate(&self, _certificate: &Path, _fingerprint: &str) -> Result<(), String> {
        Ok(())
    }
    fn manual_install(&self, certificate: &Path) -> String;
    fn manual_uninstall(&self, certificate: &Path, fingerprint: &str) -> String;
    fn old_ca_warning(&self, certificate: &Path, fingerprint: &str) -> Option<String>;
}

struct UnsupportedBackend;

impl Backend for UnsupportedBackend {
    fn check(&self, _certificate: &Path, _fingerprint: &str) -> CheckResult {
        CheckResult {
            state: TrustState::Unknown,
            detail: Some("System CA trust checks are not supported on this platform.".to_owned()),
        }
    }

    fn install(&self, _certificate: &Path) -> Result<(), String> {
        Err("System CA trust operations are not supported on this platform.".to_owned())
    }

    fn uninstall(&self, _certificate: &Path, _fingerprint: &str) -> Result<(), String> {
        Err("System CA trust operations are not supported on this platform.".to_owned())
    }

    fn manual_install(&self, _certificate: &Path) -> String {
        "Add the CA certificate to the system trust store manually.".to_owned()
    }

    fn manual_uninstall(&self, _certificate: &Path, _fingerprint: &str) -> String {
        "Remove the CA certificate from the system trust store manually.".to_owned()
    }

    fn old_ca_warning(&self, _certificate: &Path, _fingerprint: &str) -> Option<String> {
        None
    }
}

pub(super) const OLD_CA_WARNING: &str =
    "A previous reqlog CA may still be trusted by the system; remove the old trust entry if needed";

fn current_backend() -> Box<dyn Backend> {
    match std::env::consts::OS {
        "macos" => Box::new(macos::MacBackend),
        "linux" => Box::new(linux::LinuxBackend),
        _ => Box::new(UnsupportedBackend),
    }
}

/// 将当前 CA 安装到本地系统信任库。
pub fn install(data_dir: &DataDir) -> Result<TrustReport, CaTrustError> {
    let backend = current_backend();
    install_with(data_dir, &*backend)
}

/// 从本地系统信任库中移除当前 CA。
pub fn uninstall(data_dir: &DataDir) -> Result<TrustReport, CaTrustError> {
    let backend = current_backend();
    uninstall_with(data_dir, &*backend)
}

/// 报告当前 CA 是否受本地系统信任。
pub fn status(data_dir: &DataDir) -> Result<TrustReport, CaTrustError> {
    let backend = current_backend();
    status_with(data_dir, &*backend)
}

/// 加载当前 CA 并检查其信任状态，未受信任时执行安装，安装后再次检查。
/// 安装失败或安装后仍未受信任时返回包含手动步骤的错误。
fn install_with(data_dir: &DataDir, backend: &dyn Backend) -> Result<TrustReport, CaTrustError> {
    let context = load_context(data_dir)?;
    let current = backend.check(&context.certificate_path, &context.fingerprint_sha256);
    if current.state == TrustState::Trusted {
        return Ok(report(&context, TrustState::Trusted, false, current.detail));
    }

    if let Err(detail) = backend.install(&context.certificate_path) {
        return Err(operation_failed(
            "CA installation",
            detail,
            backend.manual_install(&context.certificate_path),
        ));
    }

    let after = backend.check(&context.certificate_path, &context.fingerprint_sha256);
    if after.state != TrustState::Trusted {
        let detail = after
            .detail
            .unwrap_or_else(|| format!("system trust state after installation is {}", after.state));
        return Err(operation_failed(
            "CA installation",
            detail,
            backend.manual_install(&context.certificate_path),
        ));
    }

    Ok(report(&context, TrustState::Trusted, true, after.detail))
}

/// 检查当前 CA 的信任状态：已不受信任时仅清理残留证书并返回未变更的报告。
/// 否则执行移除、清理残留证书并重新检查，操作失败或移除后仍受信任时返回包含手动步骤的错误。
fn uninstall_with(data_dir: &DataDir, backend: &dyn Backend) -> Result<TrustReport, CaTrustError> {
    let context = load_context(data_dir)?;
    let current = backend.check(&context.certificate_path, &context.fingerprint_sha256);
    if current.state == TrustState::NotTrusted {
        cleanup_certificate(backend, &context)?;
        return Ok(report(
            &context,
            TrustState::NotTrusted,
            false,
            current.detail,
        ));
    }

    if let Err(detail) = backend.uninstall(&context.certificate_path, &context.fingerprint_sha256) {
        return Err(operation_failed(
            "CA trust removal",
            detail,
            backend.manual_uninstall(&context.certificate_path, &context.fingerprint_sha256),
        ));
    }
    cleanup_certificate(backend, &context)?;

    let after = backend.check(&context.certificate_path, &context.fingerprint_sha256);
    if after.state == TrustState::Trusted {
        let detail = after
            .detail
            .unwrap_or_else(|| "the CA is still trusted after removal".to_owned());
        return Err(operation_failed(
            "CA trust removal",
            detail,
            backend.manual_uninstall(&context.certificate_path, &context.fingerprint_sha256),
        ));
    }

    Ok(report(&context, after.state, true, after.detail))
}

fn cleanup_certificate(backend: &dyn Backend, context: &TrustContext) -> Result<(), CaTrustError> {
    if std::env::var_os("REQLOG_TEST_SKIP_CA_INSTALL").is_some() {
        return Ok(());
    }
    if let Err(detail) =
        backend.cleanup_certificate(&context.certificate_path, &context.fingerprint_sha256)
    {
        return Err(operation_failed(
            "CA certificate removal",
            detail,
            backend.manual_uninstall(&context.certificate_path, &context.fingerprint_sha256),
        ));
    }
    Ok(())
}

fn status_with(data_dir: &DataDir, backend: &dyn Backend) -> Result<TrustReport, CaTrustError> {
    let context = load_context(data_dir)?;
    let check = backend.check(&context.certificate_path, &context.fingerprint_sha256);
    let mut output = report(&context, check.state, false, check.detail);
    if check.state == TrustState::NotTrusted {
        output.warning =
            backend.old_ca_warning(&context.certificate_path, &context.fingerprint_sha256);
    }
    Ok(output)
}

fn load_context(data_dir: &DataDir) -> Result<TrustContext, CaTrustError> {
    if !data_dir.root().is_dir() {
        return Err(CaTrustError::NotInitialized);
    }
    let certificate_path = data_dir.ca_certificate();
    if !certificate_path.is_file() {
        return Err(CaTrustError::MissingCertificate {
            path: certificate_path,
        });
    }
    let fingerprint_sha256 = ca::certificate_fingerprint_sha256(&certificate_path)?;
    Ok(TrustContext {
        certificate_path,
        fingerprint_sha256,
    })
}

fn report(
    context: &TrustContext,
    state: TrustState,
    changed: bool,
    detail: Option<String>,
) -> TrustReport {
    TrustReport {
        certificate_path: context.certificate_path.clone(),
        fingerprint_sha256: context.fingerprint_sha256.clone(),
        state,
        changed,
        detail,
        warning: None,
    }
}

fn operation_failed(operation: &'static str, detail: String, manual: String) -> CaTrustError {
    CaTrustError::OperationFailed {
        operation,
        detail,
        manual,
    }
}

pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn output_detail(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stderr.trim().to_owned(),
        (true, false) => stdout.trim().to_owned(),
        (false, false) => format!("{}\n{}", stderr.trim(), stdout.trim()),
    };
    if detail.is_empty() {
        format!("command exited with status {}", output.status)
    } else {
        detail
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::cmd::init;

    struct FakeBackend {
        state: RefCell<TrustState>,
        install_result: Result<(), String>,
        uninstall_result: Result<(), String>,
        old_warning: Option<String>,
        install_calls: Cell<usize>,
        uninstall_calls: Cell<usize>,
        cleanup_calls: Cell<usize>,
    }

    impl FakeBackend {
        fn new(state: TrustState) -> Self {
            Self {
                state: RefCell::new(state),
                install_result: Ok(()),
                uninstall_result: Ok(()),
                old_warning: None,
                install_calls: Cell::new(0),
                uninstall_calls: Cell::new(0),
                cleanup_calls: Cell::new(0),
            }
        }
    }

    impl Backend for FakeBackend {
        fn check(&self, _certificate: &Path, _fingerprint: &str) -> CheckResult {
            CheckResult {
                state: *self.state.borrow(),
                detail: None,
            }
        }

        fn install(&self, _certificate: &Path) -> Result<(), String> {
            self.install_calls.set(self.install_calls.get() + 1);
            if let Err(detail) = &self.install_result {
                return Err(detail.clone());
            }
            self.state.replace(TrustState::Trusted);
            Ok(())
        }

        fn uninstall(&self, _certificate: &Path, _fingerprint: &str) -> Result<(), String> {
            self.uninstall_calls.set(self.uninstall_calls.get() + 1);
            if let Err(detail) = &self.uninstall_result {
                return Err(detail.clone());
            }
            self.state.replace(TrustState::NotTrusted);
            Ok(())
        }

        fn cleanup_certificate(
            &self,
            _certificate: &Path,
            _fingerprint: &str,
        ) -> Result<(), String> {
            self.cleanup_calls.set(self.cleanup_calls.get() + 1);
            Ok(())
        }

        fn manual_install(&self, _certificate: &Path) -> String {
            "manual install".to_owned()
        }

        fn manual_uninstall(&self, _certificate: &Path, _fingerprint: &str) -> String {
            "manual uninstall".to_owned()
        }

        fn old_ca_warning(&self, _certificate: &Path, _fingerprint: &str) -> Option<String> {
            self.old_warning.clone()
        }
    }

    fn initialized_data_dir() -> (tempfile::TempDir, DataDir) {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        (temporary, data_dir)
    }

    #[test]
    fn install_is_skipped_when_already_trusted() {
        let (_temporary, data_dir) = initialized_data_dir();
        let backend = FakeBackend::new(TrustState::Trusted);

        let report = install_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::Trusted);
        assert!(!report.changed);
        assert_eq!(backend.install_calls.get(), 0);
    }

    #[test]
    fn install_updates_state_and_reports_change() {
        let (_temporary, data_dir) = initialized_data_dir();
        let backend = FakeBackend::new(TrustState::NotTrusted);

        let report = install_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::Trusted);
        assert!(report.changed);
        assert_eq!(backend.install_calls.get(), 1);
    }

    #[test]
    fn install_failure_includes_manual_steps() {
        let (_temporary, data_dir) = initialized_data_dir();
        let mut backend = FakeBackend::new(TrustState::NotTrusted);
        backend.install_result = Err("administrator denied".to_owned());

        let error = install_with(&data_dir, &backend).unwrap_err();

        let message = error.to_string();
        assert!(message.contains("administrator denied"));
        assert!(message.contains("Manual steps"));
        assert!(message.contains("manual install"));
    }

    #[test]
    fn uninstall_is_skipped_when_not_trusted() {
        let (_temporary, data_dir) = initialized_data_dir();
        let backend = FakeBackend::new(TrustState::NotTrusted);

        let report = uninstall_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::NotTrusted);
        assert!(!report.changed);
        assert_eq!(backend.uninstall_calls.get(), 0);
        assert_eq!(backend.cleanup_calls.get(), 1);
    }

    #[test]
    fn uninstall_updates_state() {
        let (_temporary, data_dir) = initialized_data_dir();
        let backend = FakeBackend::new(TrustState::Trusted);

        let report = uninstall_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::NotTrusted);
        assert!(report.changed);
        assert_eq!(backend.uninstall_calls.get(), 1);
        assert_eq!(backend.cleanup_calls.get(), 1);
    }

    #[test]
    fn status_requires_initialization() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        let backend = FakeBackend::new(TrustState::Trusted);

        let error = status_with(&data_dir, &backend).unwrap_err();

        assert!(matches!(error, CaTrustError::NotInitialized));
    }

    #[test]
    fn status_reports_fingerprint_and_state() {
        let (_temporary, data_dir) = initialized_data_dir();
        let backend = FakeBackend::new(TrustState::Unknown);

        let report = status_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::Unknown);
        assert_eq!(report.fingerprint_sha256.len(), 64);
        assert_eq!(report.certificate_path, data_dir.ca_certificate());
    }

    #[test]
    fn status_reports_a_warning_for_a_previous_ca() {
        let (_temporary, data_dir) = initialized_data_dir();
        let mut backend = FakeBackend::new(TrustState::NotTrusted);
        backend.old_warning = Some("old CA warning".to_owned());

        let report = status_with(&data_dir, &backend).unwrap();

        assert_eq!(report.state, TrustState::NotTrusted);
        assert_eq!(report.warning.as_deref(), Some("old CA warning"));
    }
}
