/// 每用户存储根路径与目录布局。
pub mod data_dir;
/// 用于私有、原子写入运行时数据的文件系统辅助函数。
pub mod fsutil;
/// 按模式划分的会话文件与带版本的 JSONL 读取器。
pub mod session;

pub use data_dir::{DataDir, DataDirError};
