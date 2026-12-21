use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use thiserror::Error;

use crate::ca::trust::{self, CaTrustError, TrustReport, TrustState};
use crate::config::paths::DATA_DIR_NAME;
use crate::storage::DataDir;

/// 一次成功的 `reqlog reset` 操作结果。
#[derive(Debug)]
pub struct ResetReport {
    /// reqlog 数据目录的路径。
    pub data_directory: PathBuf,
    /// 是否移除了现有的数据目录。
    pub removed_data: bool,
    /// 数据目录存在时移除 CA 信任的结果。
    pub ca_trust: Option<TrustReport>,
}

/// 导致无法完整重置的错误。
#[derive(Debug, Error)]
pub enum ResetError {
    /// 所选路径不是预期的 reqlog 数据目录。
    #[error("Refusing to remove {path}: it is not the reqlog data directory")]
    UnexpectedPath {
        /// 被拒绝的路径。
        path: PathBuf,
    },
    /// 无法检查数据目录。
    #[error("Failed to inspect {path}: {source}")]
    Inspect {
        /// 无法检查的路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 数据目录路径不是常规目录。
    #[error("Refusing to remove {path}: it is not a directory")]
    NotDirectory {
        /// 被拒绝的路径。
        path: PathBuf,
    },
    /// 从系统信任库移除 CA 失败。
    #[error(transparent)]
    Trust(#[from] CaTrustError),
    /// 移除数据目录失败。
    #[error("Failed to remove reqlog data directory {path}: {source}")]
    Remove {
        /// 无法移除的数据目录。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
}

/// 从系统信任中移除当前 CA 并删除 reqlog 数据目录。
pub fn run(data_dir: &DataDir) -> Result<ResetReport, ResetError> {
    run_with(data_dir, trust::uninstall)
}

/// 运行 `reqlog reset`：移除 CA 信任条目与数据目录。
pub fn run_command() -> Result<ExitCode> {
    let data_dir = DataDir::discover().context("unable to locate the reqlog data directory")?;
    let report = run(&data_dir).context("reset failed")?;
    print_reset_report(&report);
    Ok(ExitCode::SUCCESS)
}

/// 打印重置结果，包括数据目录是否被删除以及 CA 信任清理的状态、详情和警告。
fn print_reset_report(report: &ResetReport) {
    if !report.removed_data {
        println!(
            "No reqlog data directory exists at {}.",
            report.data_directory.display()
        );
        return;
    }
    println!(
        "Deleted reqlog data directory: {}",
        report.data_directory.display()
    );
    if let Some(trust) = &report.ca_trust {
        println!("System CA trust: {}", trust.state);
        if trust.changed {
            println!("Removed the current CA from the system trust store.");
        } else if trust.state == TrustState::NotTrusted {
            println!("The current CA was not trusted; no trust change was needed.");
        }
        if let Some(detail) = &trust.detail {
            println!("Detail: {detail}");
        }
        if let Some(warning) = &trust.warning {
            println!("Warning: {warning}");
        }
    }
    println!("Run `reqlog init` to initialize again.");
}

/// 校验路径确实是 reqlog 数据目录后执行 CA 反安装并删除整个数据目录。
///
/// 数据目录不存在时视为无需处理；CA 反安装失败时保留数据目录并返回错误。
fn run_with<F>(data_dir: &DataDir, uninstall: F) -> Result<ResetReport, ResetError>
where
    F: FnOnce(&DataDir) -> Result<TrustReport, CaTrustError>,
{
    let root = data_dir.root();
    if root.file_name().and_then(|name| name.to_str()) != Some(DATA_DIR_NAME) {
        return Err(ResetError::UnexpectedPath {
            path: root.to_path_buf(),
        });
    }
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(ResetError::NotDirectory {
                path: root.to_path_buf(),
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ResetReport {
                data_directory: root.to_path_buf(),
                removed_data: false,
                ca_trust: None,
            });
        }
        Err(source) => {
            return Err(ResetError::Inspect {
                path: root.to_path_buf(),
                source,
            });
        }
    }

    let ca_trust = uninstall(data_dir)?;
    fs::remove_dir_all(root).map_err(|source| ResetError::Remove {
        path: root.to_path_buf(),
        source,
    })?;
    Ok(ResetReport {
        data_directory: root.to_path_buf(),
        removed_data: true,
        ca_trust: Some(ca_trust),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use super::*;
    use crate::ca::trust::TrustState;

    fn report(data_dir: &DataDir) -> TrustReport {
        TrustReport {
            certificate_path: data_dir.ca_certificate(),
            fingerprint_sha256: "test".to_owned(),
            state: TrustState::NotTrusted,
            changed: false,
            detail: None,
            warning: None,
        }
    }

    fn prepared_data_dir() -> (tempfile::TempDir, DataDir) {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        fs::create_dir_all(data_dir.state_dir()).unwrap();
        (temporary, data_dir)
    }

    #[test]
    fn removes_data_after_ca_uninstall() {
        let (_temporary, data_dir) = prepared_data_dir();
        let called = Cell::new(false);

        let result = run_with(&data_dir, |dir| {
            assert!(dir.root().is_dir());
            called.set(true);
            Ok(report(dir))
        })
        .unwrap();

        assert!(called.get());
        assert!(result.removed_data);
        assert!(result.ca_trust.is_some());
        assert!(!data_dir.root().exists());
    }

    #[test]
    fn keeps_data_when_ca_uninstall_fails() {
        let (_temporary, data_dir) = prepared_data_dir();
        let error = run_with(&data_dir, |dir| {
            Err(CaTrustError::MissingCertificate {
                path: dir.ca_certificate(),
            })
        })
        .unwrap_err();

        assert!(matches!(error, ResetError::Trust(_)));
        assert!(data_dir.root().is_dir());
    }

    #[test]
    fn missing_data_directory_is_a_no_op() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));

        let result = run_with(&data_dir, |_| panic!("must not check CA trust")).unwrap();

        assert!(!result.removed_data);
        assert!(result.ca_trust.is_none());
    }

    #[test]
    fn refuses_a_directory_not_named_reqlog() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(temporary.path().join("other"));
        fs::create_dir_all(data_dir.root()).unwrap();

        let error = run_with(&data_dir, |_| panic!("must not remove unexpected path")).unwrap_err();

        assert!(matches!(error, ResetError::UnexpectedPath { .. }));
        assert!(data_dir.root().is_dir());
    }
}
