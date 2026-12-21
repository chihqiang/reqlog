use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use thiserror::Error;

use crate::ca::trust::{self, TrustReport};
use crate::ca::{self, CaError};
use crate::storage::{DataDir, DataDirError, fsutil};

/// 检查、创建或替换 CA 文件的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaAction {
    /// 由于不存在 CA 而新生成。
    Created,
    /// 保留了现有 CA 文件。
    Reused,
    /// 显式替换了现有 CA 文件。
    Renewed,
}

/// 一次成功的 `reqlog init` 操作摘要。
#[derive(Debug)]
pub struct InitReport {
    /// CA 文件发生了什么。
    pub ca_action: CaAction,
    /// CA 证书路径。
    pub ca_certificate_path: PathBuf,
    /// CA 私钥路径。
    pub ca_private_key_path: PathBuf,
}

/// 初始化操作抛出的错误。
#[derive(Debug, Error)]
pub enum InitError {
    /// 数据目录准备失败。
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    /// CA 生成失败。
    #[error(transparent)]
    Ca(#[from] CaError),
    /// 无法写入私有文件。
    #[error("Failed to write {path}: {source}")]
    Write {
        /// 无法写入的文件。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 无法限制现有私有文件的权限。
    #[error("Failed to restrict permissions on {path}: {source}")]
    SetPermissions {
        /// 无法更改权限的文件。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// CA 文件对中只存在一项。
    #[error(
        "CA files are incomplete: missing {missing_path}; run `reqlog init --renew-ca` to rebuild"
    )]
    IncompleteCa {
        /// 缺失的证书或私钥路径。
        missing_path: PathBuf,
    },
}

/// 初始化数据根目录与 CA。
///
/// 仅在缺失时创建 CA 文件。传入 `renew_ca = true`
/// 会替换现有 CA 文件。此函数不会修改系统信任；
/// `init` 命令会在调用后安装信任。
pub fn initialize(data_dir: &DataDir, renew_ca: bool) -> Result<InitReport, InitError> {
    data_dir.ensure_layout()?;

    let certificate_path = data_dir.ca_certificate();
    let private_key_path = data_dir.ca_private_key();
    let certificate_exists = certificate_path.exists();
    let private_key_exists = private_key_path.exists();

    let ca_action = if renew_ca {
        write_new_ca(data_dir)?;
        if certificate_exists || private_key_exists {
            CaAction::Renewed
        } else {
            CaAction::Created
        }
    } else {
        match (certificate_exists, private_key_exists) {
            (true, true) => {
                restrict_private(&certificate_path)?;
                restrict_private(&private_key_path)?;
                CaAction::Reused
            }
            (false, false) => {
                write_new_ca(data_dir)?;
                CaAction::Created
            }
            (true, false) => {
                return Err(InitError::IncompleteCa {
                    missing_path: private_key_path,
                });
            }
            (false, true) => {
                return Err(InitError::IncompleteCa {
                    missing_path: certificate_path,
                });
            }
        }
    };

    Ok(InitReport {
        ca_action,
        ca_certificate_path: certificate_path,
        ca_private_key_path: private_key_path,
    })
}

/// 运行 `reqlog init`：创建数据根目录与 CA，然后安装 CA 信任。
pub fn run_command(renew_ca: bool) -> Result<ExitCode> {
    let data_dir = DataDir::discover().context("unable to locate the reqlog data directory")?;
    let report = initialize(&data_dir, renew_ca).context("initialization failed")?;
    print_init_report(&data_dir, &report);
    install_ca_trust(&data_dir)?;
    Ok(ExitCode::SUCCESS)
}

fn install_ca_trust(data_dir: &DataDir) -> Result<()> {
    if std::env::var_os("REQLOG_TEST_SKIP_CA_INSTALL").is_some() {
        println!("Skipping system CA trust installation (test mode).");
        return Ok(());
    }
    let report = trust::install(data_dir).context("CA trust installation failed")?;
    if report.changed {
        println!("Installed the current CA into the system trust store.");
    } else {
        println!("The current CA was already trusted.");
    }
    print_trust_report(&report);
    Ok(())
}

fn print_init_report(data_dir: &DataDir, report: &InitReport) {
    println!("Data directory: {}", data_dir.root().display());
    println!(
        "CA certificate: {} ({})",
        report.ca_certificate_path.display(),
        ca_action_label(report.ca_action)
    );
    println!(
        "CA private key: {} ({})",
        report.ca_private_key_path.display(),
        ca_action_label(report.ca_action)
    );
    if report.ca_action == CaAction::Renewed {
        println!(
            "Warning: the CA was rebuilt. Any remaining trust in the old CA must be removed manually, and all clients must trust the new CA again."
        );
    }
}

fn ca_action_label(action: CaAction) -> &'static str {
    match action {
        CaAction::Created => "generated",
        CaAction::Reused => "existing",
        CaAction::Renewed => "renewed",
    }
}

fn print_trust_report(report: &TrustReport) {
    println!("CA certificate: {}", report.certificate_path.display());
    println!("SHA-256 fingerprint: {}", report.fingerprint_sha256);
    println!("System trust: {}", report.state);
    if let Some(detail) = &report.detail {
        println!("Detail: {detail}");
    }
    if let Some(warning) = &report.warning {
        println!("Warning: {warning}");
    }
}

fn write_new_ca(data_dir: &DataDir) -> Result<(), InitError> {
    let generated = ca::generate()?;
    write_private(
        &data_dir.ca_certificate(),
        generated.certificate_pem.as_bytes(),
    )?;
    write_private(
        &data_dir.ca_private_key(),
        generated.private_key_pem.as_bytes(),
    )?;
    Ok(())
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), InitError> {
    fsutil::write_private_atomic(path, contents).map_err(|source| InitError::Write {
        path: path.to_path_buf(),
        source,
    })
}

fn restrict_private(path: &Path) -> Result<(), InitError> {
    fsutil::restrict_private_file(path).map_err(|source| InitError::SetPermissions {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn temporary_data_dir() -> (tempfile::TempDir, DataDir) {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        (temporary, data_dir)
    }

    #[test]
    fn fresh_initialization_creates_layout_and_ca() {
        let (_temporary, data_dir) = temporary_data_dir();

        let report = initialize(&data_dir, false).unwrap();

        assert_eq!(report.ca_action, CaAction::Created);
        assert!(data_dir.ca_certificate().is_file());
        assert!(data_dir.ca_private_key().is_file());
        assert!(!data_dir.sessions_dir().exists());
        assert!(data_dir.state_dir().is_dir());
    }

    #[test]
    fn second_initialization_is_idempotent() {
        let (_temporary, data_dir) = temporary_data_dir();
        initialize(&data_dir, false).unwrap();
        let certificate_before = fs::read(data_dir.ca_certificate()).unwrap();
        let key_before = fs::read(data_dir.ca_private_key()).unwrap();

        let report = initialize(&data_dir, false).unwrap();

        assert_eq!(report.ca_action, CaAction::Reused);
        assert_eq!(
            fs::read(data_dir.ca_certificate()).unwrap(),
            certificate_before
        );
        assert_eq!(fs::read(data_dir.ca_private_key()).unwrap(), key_before);
    }

    #[test]
    fn renew_replaces_ca_key_material() {
        let (_temporary, data_dir) = temporary_data_dir();
        initialize(&data_dir, false).unwrap();
        let certificate_before = fs::read(data_dir.ca_certificate()).unwrap();
        let key_before = fs::read(data_dir.ca_private_key()).unwrap();

        let report = initialize(&data_dir, true).unwrap();

        assert_eq!(report.ca_action, CaAction::Renewed);
        assert_ne!(
            fs::read(data_dir.ca_certificate()).unwrap(),
            certificate_before
        );
        assert_ne!(fs::read(data_dir.ca_private_key()).unwrap(), key_before);
    }

    #[test]
    fn partial_ca_state_requires_an_explicit_renewal() {
        let (_temporary, data_dir) = temporary_data_dir();
        initialize(&data_dir, false).unwrap();
        fs::remove_file(data_dir.ca_private_key()).unwrap();

        let error = initialize(&data_dir, false).unwrap_err();

        assert!(matches!(error, InitError::IncompleteCa { .. }));
        assert!(initialize(&data_dir, true).is_ok());
        assert!(data_dir.ca_private_key().is_file());
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let (_temporary, data_dir) = temporary_data_dir();
        initialize(&data_dir, false).unwrap();

        for file in [data_dir.ca_certificate(), data_dir.ca_private_key()] {
            let mode = fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn existing_private_permissions_are_tightened() {
        use std::os::unix::fs::PermissionsExt;

        let (_temporary, data_dir) = temporary_data_dir();
        initialize(&data_dir, false).unwrap();
        for file in [data_dir.ca_certificate(), data_dir.ca_private_key()] {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        }

        initialize(&data_dir, false).unwrap();

        for file in [data_dir.ca_certificate(), data_dir.ca_private_key()] {
            let mode = fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
