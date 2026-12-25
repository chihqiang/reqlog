/// 按文本处理的固定 media type 列表（不含 `text/` 前缀及 `+json`/`+xml` 后缀规则）。
pub const TEXT_MEDIA_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/javascript",
    "application/x-javascript",
    "application/x-www-form-urlencoded",
    "application/graphql",
    "application/x-ndjson",
    "application/yaml",
    "application/x-yaml",
    "application/toml",
    "application/sql",
];

/// 按二进制预览处理的固定 media type 列表（不含 `image/` 等前缀规则）。
pub const BINARY_MEDIA_TYPES: &[&str] = &[
    "application/octet-stream",
    "application/pdf",
    "application/zip",
    "application/gzip",
    "application/x-gzip",
    "application/x-tar",
    "application/wasm",
];

/// 按文本处理的 media type 前缀。
pub const TEXT_MEDIA_TYPE_PREFIXES: &[&str] = &["text/"];

/// 按文本处理的 media type 后缀。
pub const TEXT_MEDIA_TYPE_SUFFIXES: &[&str] = &["+json", "+xml"];

/// 按二进制预览处理的 media type 前缀。
pub const BINARY_MEDIA_TYPE_PREFIXES: &[&str] = &["image/", "audio/", "video/", "font/"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_type_lists_are_disjoint() {
        assert!(
            TEXT_MEDIA_TYPES
                .iter()
                .all(|media_type| !BINARY_MEDIA_TYPES.contains(media_type))
        );
        assert!(
            TEXT_MEDIA_TYPE_PREFIXES
                .iter()
                .all(|prefix| !BINARY_MEDIA_TYPE_PREFIXES.contains(prefix))
        );
    }
}
