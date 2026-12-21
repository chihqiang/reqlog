use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 捕获的请求或响应正文。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    /// 捕获的（可能已截断的）字节，使用标准 base64 编码。
    pub data_base64: String,
    /// 捕获的字节数。
    pub captured_bytes: u64,
    /// 已知时的正文总大小。
    pub total_bytes: Option<u64>,
    /// 捕获的正文是否不完整。
    pub truncated: bool,
}

/// 解码捕获正文时发现的错误。
#[derive(Debug, Error)]
pub enum BodyError {
    /// 正文数据不是有效的 base64。
    #[error("Body data is not valid base64: {0}")]
    Base64(#[from] base64::DecodeError),
    /// 记录的捕获大小与解码后的字节数不匹配。
    #[error("Captured body size {captured} does not match decoded size {actual}")]
    SizeMismatch {
        /// 记录中保存的大小。
        captured: u64,
        /// 解码后字节的大小。
        actual: usize,
    },
    /// 总大小小于捕获大小。
    #[error("Total body size {total} is smaller than captured size {captured}")]
    InvalidTotal {
        /// 记录中保存的捕获大小。
        captured: u64,
        /// 记录中保存的总大小。
        total: u64,
    },
}

impl Body {
    /// 解码并校验 base64 正文数据。
    pub fn decoded_bytes(&self) -> Result<Vec<u8>, BodyError> {
        let bytes = STANDARD.decode(self.data_base64.as_bytes())?;
        if self.captured_bytes != bytes.len() as u64 {
            return Err(BodyError::SizeMismatch {
                captured: self.captured_bytes,
                actual: bytes.len(),
            });
        }
        if let Some(total) = self.total_bytes
            && total < self.captured_bytes
        {
            return Err(BodyError::InvalidTotal {
                captured: self.captured_bytes,
                total,
            });
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_decodes_and_validates_metadata() {
        let body = Body {
            data_base64: STANDARD.encode(b"hello"),
            captured_bytes: 5,
            total_bytes: Some(8),
            truncated: true,
        };

        assert_eq!(body.decoded_bytes().unwrap(), b"hello");
    }

    #[test]
    fn body_rejects_size_mismatches() {
        let body = Body {
            data_base64: STANDARD.encode(b"hello"),
            captured_bytes: 4,
            total_bytes: None,
            truncated: false,
        };

        assert!(matches!(
            body.decoded_bytes(),
            Err(BodyError::SizeMismatch { .. })
        ));
    }
}
