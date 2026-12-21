/// 自签名 CA 的生成与证书指纹。
pub mod certificate;
/// 本地 reqlog CA 的系统信任库操作。
pub mod trust;

pub(crate) use certificate::fingerprint_sha256_hex;
pub use certificate::{CaError, GeneratedCa, certificate_fingerprint_sha256, generate};
