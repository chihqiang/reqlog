use std::path::{Path, PathBuf};

/// 每用户 reqlog 数据根目录的目录名。
pub const DATA_DIR_NAME: &str = ".reqlog";
/// 生成的 CA 证书文件名。
pub const CA_CERTIFICATE_FILE: &str = "ca.crt";
/// 生成的 CA 私钥文件名。
pub const CA_PRIVATE_KEY_FILE: &str = "ca.key";
/// 会话文件目录名。
pub const SESSIONS_DIR: &str = "sessions";
/// 运行时状态的目录名。
pub const STATE_DIR: &str = "state";
/// 保存的系统代理恢复状态的文件名。
pub const STATE_FILE: &str = "system-proxy.json";

/// 返回当前用户的 reqlog 数据根目录路径；无法确定主目录时返回 `None`。
pub fn data_dir_path() -> Option<PathBuf> {
    home::home_dir().map(|home| data_dir_path_in(&home))
}

/// 返回指定主目录下的 reqlog 数据根目录路径。
pub fn data_dir_path_in(home: &Path) -> PathBuf {
    home.join(DATA_DIR_NAME)
}
