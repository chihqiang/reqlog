use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::paths::{
    CA_CERTIFICATE_FILE, CA_PRIVATE_KEY_FILE, SESSIONS_DIR, STATE_DIR, data_dir_path,
};
use crate::storage::fsutil;

/// 解析或准备数据根目录时可能出现的错误。
#[derive(Debug, Error)]
pub enum DataDirError {
    /// 无法解析当前用户的主目录。
    #[error("Unable to determine the current user's home directory")]
    HomeDirUnavailable,
    /// 创建或限制某个布局目录失败。
    #[error("Failed to prepare data directory {path}: {source}")]
    Layout {
        /// 无法准备的目录。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
}

/// 以 reqlog 数据目录为根的路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    root: PathBuf,
}

impl DataDir {
    /// 从当前用户主目录中发现 reqlog 数据目录。
    pub fn discover() -> Result<Self, DataDirError> {
        let root = data_dir_path().ok_or(DataDirError::HomeDirUnavailable)?;
        Ok(Self::new(root))
    }

    /// 基于显式路径构造数据目录视图。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 返回根路径。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回存放自动保存会话文件的目录。
    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join(SESSIONS_DIR)
    }

    /// 返回用于运行时状态（如系统代理恢复）的目录。
    pub fn state_dir(&self) -> PathBuf {
        self.root.join(STATE_DIR)
    }

    /// 返回 CA 证书路径。
    pub fn ca_certificate(&self) -> PathBuf {
        self.root.join(CA_CERTIFICATE_FILE)
    }

    /// 返回 CA 私钥路径。
    pub fn ca_private_key(&self) -> PathBuf {
        self.root.join(CA_PRIVATE_KEY_FILE)
    }

    /// 创建数据根目录与状态目录。
    ///
    /// 在 Unix 上，这些目录以仅所有者可访问的权限创建。
    pub fn ensure_layout(&self) -> Result<(), DataDirError> {
        let state_dir = self.state_dir();
        for path in [self.root(), state_dir.as_path()] {
            fsutil::ensure_private_dir(path).map_err(|source| DataDirError::Layout {
                path: path.to_path_buf(),
                source,
            })?;
        }
        Ok(())
    }

    /// 在启用自动保存时创建会话目录。
    pub fn ensure_sessions_dir(&self) -> Result<(), DataDirError> {
        let path = self.sessions_dir();
        fsutil::ensure_private_dir(&path).map_err(|source| DataDirError::Layout {
            path: path.to_path_buf(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_paths_live_under_the_root() {
        let root = PathBuf::from("/tmp/reqlog-test");
        let data_dir = DataDir::new(&root);

        assert_eq!(data_dir.sessions_dir(), root.join("sessions"));
        assert_eq!(data_dir.state_dir(), root.join("state"));
        assert_eq!(data_dir.ca_certificate(), root.join("ca.crt"));
        assert_eq!(data_dir.ca_private_key(), root.join("ca.key"));
    }

    #[test]
    fn ensure_layout_creates_expected_directories() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));

        data_dir.ensure_layout().unwrap();

        assert!(data_dir.root().is_dir());
        assert!(data_dir.state_dir().is_dir());
        assert!(!data_dir.sessions_dir().exists());
        data_dir.ensure_sessions_dir().unwrap();
        assert!(data_dir.sessions_dir().is_dir());
    }
}
