use crate::defs::media::{
    BINARY_MEDIA_TYPE_PREFIXES, BINARY_MEDIA_TYPES, TEXT_MEDIA_TYPE_PREFIXES,
    TEXT_MEDIA_TYPE_SUFFIXES, TEXT_MEDIA_TYPES,
};

/// 请求/响应内容类别，用于列表 TYPE 列与过滤条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    /// JSON 内容。
    Json,
    /// XML 内容。
    Xml,
    /// HTML 文档。
    Doc,
    /// 表单或 multipart 内容。
    Form,
    /// 其他文本内容。
    Text,
    /// 二进制内容。
    Binary,
    /// WebSocket 会话。
    WebSocket,
    /// 未解密的 CONNECT 隧道。
    Tunnel,
    /// 无法判断的缺失内容类型。
    Unknown,
}

impl ContentKind {
    /// 返回列表中显示的简短标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Doc => "DOC",
            Self::Form => "FORM",
            Self::Text => "TEXT",
            Self::Binary => "BIN",
            Self::WebSocket => "WS",
            Self::Tunnel => "TUN",
            Self::Unknown => "-",
        }
    }

    /// 解析过滤条件中的内容类别名称，支持简短标签和常见别名。
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "xml" => Some(Self::Xml),
            "doc" | "html" => Some(Self::Doc),
            "form" => Some(Self::Form),
            "text" | "txt" => Some(Self::Text),
            "bin" | "binary" => Some(Self::Binary),
            "ws" | "websocket" => Some(Self::WebSocket),
            "tun" | "tunnel" => Some(Self::Tunnel),
            "unknown" | "other" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// 根据 `Content-Type` 值判断内容类别；空值返回 `Unknown`。
    pub fn classify(content_type: &str) -> Self {
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media_type.is_empty() {
            return Self::Unknown;
        }
        if media_type == "application/json"
            || media_type == "text/json"
            || media_type.ends_with("+json")
        {
            return Self::Json;
        }
        if media_type == "text/html" || media_type == "application/xhtml+xml" {
            return Self::Doc;
        }
        if media_type == "application/xml"
            || media_type == "text/xml"
            || media_type.ends_with("+xml")
        {
            return Self::Xml;
        }
        if media_type == "application/x-www-form-urlencoded" || media_type.starts_with("multipart/")
        {
            return Self::Form;
        }
        if TEXT_MEDIA_TYPE_PREFIXES
            .iter()
            .any(|prefix| media_type.starts_with(prefix))
            || TEXT_MEDIA_TYPES
                .iter()
                .any(|known| media_type.eq_ignore_ascii_case(known))
            || TEXT_MEDIA_TYPE_SUFFIXES
                .iter()
                .any(|suffix| media_type.ends_with(suffix))
        {
            return Self::Text;
        }
        if BINARY_MEDIA_TYPE_PREFIXES
            .iter()
            .any(|prefix| media_type.starts_with(prefix))
            || BINARY_MEDIA_TYPES
                .iter()
                .any(|known| media_type.eq_ignore_ascii_case(known))
        {
            return Self::Binary;
        }
        Self::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_labels_aliases_and_rejects_unknown_values() {
        assert_eq!(ContentKind::parse("JSON"), Some(ContentKind::Json));
        assert_eq!(ContentKind::parse("html"), Some(ContentKind::Doc));
        assert_eq!(
            ContentKind::parse("websocket"),
            Some(ContentKind::WebSocket)
        );
        assert_eq!(ContentKind::parse("txt"), Some(ContentKind::Text));
        assert_eq!(ContentKind::parse("binary"), Some(ContentKind::Binary));
        assert_eq!(ContentKind::parse("tunnel"), Some(ContentKind::Tunnel));
        assert_eq!(ContentKind::parse("other"), Some(ContentKind::Unknown));
        assert_eq!(ContentKind::parse("bogus"), None);
        assert_eq!(ContentKind::parse(""), None);
    }

    #[test]
    fn classify_handles_media_types_and_parameters() {
        assert_eq!(ContentKind::classify(""), ContentKind::Unknown);
        assert_eq!(
            ContentKind::classify("application/json; charset=utf-8"),
            ContentKind::Json
        );
        assert_eq!(
            ContentKind::classify("application/vnd.api+json"),
            ContentKind::Json
        );
        assert_eq!(ContentKind::classify("application/xml"), ContentKind::Xml);
        assert_eq!(
            ContentKind::classify("text/html; charset=utf-8"),
            ContentKind::Doc
        );
        assert_eq!(
            ContentKind::classify("application/x-www-form-urlencoded"),
            ContentKind::Form
        );
        assert_eq!(
            ContentKind::classify("multipart/form-data; boundary=x"),
            ContentKind::Form
        );
        assert_eq!(ContentKind::classify("text/plain"), ContentKind::Text);
        assert_eq!(ContentKind::classify("image/png"), ContentKind::Binary);
        assert_eq!(
            ContentKind::classify("application/octet-stream"),
            ContentKind::Binary
        );
        assert_eq!(
            ContentKind::classify("application/x-unknown"),
            ContentKind::Unknown
        );
    }
}
