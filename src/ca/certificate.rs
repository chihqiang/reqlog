use std::fs;
use std::path::{Path, PathBuf};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// PEM 编码的 CA 证书与私钥。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedCa {
    /// PEM 格式的自签名 CA 证书。
    pub certificate_pem: String,
    /// PEM 格式的 PKCS#8 私钥。
    pub private_key_pem: String,
}

/// 生成自签名 CA 时抛出的错误。
#[derive(Debug, Error)]
pub enum CaError {
    /// 无法生成新的签名密钥。
    #[error("Failed to generate CA key: {0}")]
    GenerateKey(#[source] rcgen::Error),
    /// 无法自签名 CA 证书。
    #[error("Failed to generate CA certificate: {0}")]
    GenerateCertificate(#[source] rcgen::Error),
    /// 无法读取 CA 证书文件。
    #[error("Failed to read CA certificate {path}: {source}")]
    ReadCertificate {
        /// 无法读取的证书文件。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: std::io::Error,
    },
    /// CA 证书文件不是有效的 PEM。
    #[error("Failed to parse CA certificate {path}: {source}")]
    ParseCertificate {
        /// 无法解析的证书文件。
        path: PathBuf,
        /// 底层 PEM 解析错误。
        #[source]
        source: pem::PemError,
    },
}

/// 生成一对新的自签名 CA 证书与私钥。
pub fn generate() -> Result<GeneratedCa, CaError> {
    let key_pair = KeyPair::generate().map_err(CaError::GenerateKey)?;

    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::OrganizationName, "reqlog");
    params
        .distinguished_name
        .push(DnType::CommonName, "reqlog CA");
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];

    let certificate = params
        .self_signed(&key_pair)
        .map_err(CaError::GenerateCertificate)?;

    Ok(GeneratedCa {
        certificate_pem: certificate.pem(),
        private_key_pem: key_pair.serialize_pem(),
    })
}

/// 计算 `path` 中第一个 PEM 证书的 SHA-256 指纹。
///
/// 结果为 64 个小写十六进制字符。
pub fn certificate_fingerprint_sha256(path: &Path) -> Result<String, CaError> {
    let bytes = fs::read(path).map_err(|source| CaError::ReadCertificate {
        path: path.to_path_buf(),
        source,
    })?;
    let pem = pem::parse(&bytes).map_err(|source| CaError::ParseCertificate {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(fingerprint_sha256_hex(pem.contents()))
}

pub(crate) fn fingerprint_sha256_hex(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut fingerprint = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut fingerprint, "{byte:02x}");
    }
    fingerprint
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ca_is_pem_encoded() {
        let generated = generate().unwrap();

        assert!(
            generated
                .certificate_pem
                .starts_with("-----BEGIN CERTIFICATE-----")
        );
        assert!(
            generated
                .private_key_pem
                .starts_with("-----BEGIN PRIVATE KEY-----")
        );
    }

    #[test]
    fn each_generation_uses_new_key_material() {
        let first = generate().unwrap();
        let second = generate().unwrap();

        assert_ne!(first.private_key_pem, second.private_key_pem);
        assert_ne!(first.certificate_pem, second.certificate_pem);
    }

    #[test]
    fn certificate_fingerprint_is_sha256_hex() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ca.crt");
        let generated = generate().unwrap();
        fs::write(&path, generated.certificate_pem).unwrap();

        let fingerprint = certificate_fingerprint_sha256(&path).unwrap();

        assert_eq!(fingerprint.len(), 64);
        assert!(
            fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }
}
