use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::record::{Body, Header, Record};

use super::body_view;

/// 导出/复制菜单中的可执行操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportAction {
    /// 复制响应正文文本。
    CopyResponseBody,
    /// 复制响应状态行和响应头。
    CopyResponseHeaders,
    /// 复制请求正文文本。
    CopyRequestBody,
    /// 复制完整请求与响应文本。
    CopyExchange,
    /// 将响应正文保存到当前目录下的文件。
    SaveResponseBody,
    /// 将请求正文保存到当前目录下的文件。
    SaveRequestBody,
}

impl ExportAction {
    /// 菜单中的全部操作，按显示顺序排列。
    pub(crate) const ALL: [Self; 6] = [
        Self::CopyResponseBody,
        Self::CopyResponseHeaders,
        Self::CopyRequestBody,
        Self::CopyExchange,
        Self::SaveResponseBody,
        Self::SaveRequestBody,
    ];

    /// 菜单项显示文本。
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::CopyResponseBody => "Copy response body",
            Self::CopyResponseHeaders => "Copy response headers",
            Self::CopyRequestBody => "Copy request body",
            Self::CopyExchange => "Copy request + response text",
            Self::SaveResponseBody => "Save response body to file",
            Self::SaveRequestBody => "Save request body to file",
        }
    }
}

/// 返回响应正文的解码文本；缺少响应、缺少正文或正文为二进制时返回错误说明。
pub(crate) fn response_body_for_copy(record: &Record) -> Result<String, String> {
    let response = record
        .response
        .as_ref()
        .ok_or_else(|| "No response recorded".to_owned())?;
    let body = response
        .body
        .as_ref()
        .ok_or_else(|| "No response body".to_owned())?;
    let rendered = body_view::render(body, &response.headers).map_err(|error| error.to_string())?;
    if rendered.binary {
        return Err("Response body is binary; use Save response body to file".to_owned());
    }
    Ok(rendered.content)
}

/// 返回响应状态行与响应头的文本。
pub(crate) fn response_headers_text(record: &Record) -> Result<String, String> {
    let response = record
        .response
        .as_ref()
        .ok_or_else(|| "No response recorded".to_owned())?;
    let mut output = String::new();
    let _ = writeln!(output, "{} {}", record.http_version, response.status_code);
    for header in &response.headers {
        let _ = writeln!(output, "{}: {}", header.name, header.value);
    }
    Ok(output)
}

/// 返回请求正文的解码文本；缺少正文或正文为二进制时返回错误说明。
pub(crate) fn request_body_for_copy(record: &Record) -> Result<String, String> {
    let body = record
        .request
        .body
        .as_ref()
        .ok_or_else(|| "No request body".to_owned())?;
    let rendered =
        body_view::render(body, &record.request.headers).map_err(|error| error.to_string())?;
    if rendered.binary {
        return Err("Request body is binary; use Save request body to file".to_owned());
    }
    Ok(rendered.content)
}

/// 返回完整请求与响应文本，包含请求行、头、正文以及响应状态行、头、正文。
pub(crate) fn exchange_text(record: &Record) -> String {
    let mut output = String::new();
    let _ = writeln!(
        output,
        "{} {} {}",
        record.request.method, record.client_request_url, record.http_version
    );
    for header in &record.request.headers {
        let _ = writeln!(output, "{}: {}", header.name, header.value);
    }
    output.push('\n');
    append_body_text(
        &mut output,
        record.request.body.as_ref(),
        &record.request.headers,
    );
    output.push_str("\n\n");
    match &record.response {
        Some(response) => {
            let _ = writeln!(output, "{} {}", record.http_version, response.status_code);
            for header in &response.headers {
                let _ = writeln!(output, "{}: {}", header.name, header.value);
            }
            output.push('\n');
            append_body_text(&mut output, response.body.as_ref(), &response.headers);
        }
        None => output.push_str("(no response recorded)\n"),
    }
    output
}

fn append_body_text(output: &mut String, body: Option<&Body>, headers: &[Header]) {
    let Some(body) = body else {
        output.push_str("(no body)\n");
        return;
    };
    match body_view::render(body, headers) {
        Ok(rendered) => {
            output.push_str(&rendered.content);
            if !rendered.content.is_empty() && !rendered.content.ends_with('\n') {
                output.push('\n');
            }
            for note in rendered.notes {
                let _ = writeln!(output, "Note: {note}");
            }
        }
        Err(error) => {
            let _ = writeln!(output, "(body could not be decoded: {error})");
        }
    }
}

/// 返回解压后的响应正文字节。
pub(crate) fn response_body_bytes(record: &Record) -> Result<Vec<u8>, String> {
    let response = record
        .response
        .as_ref()
        .ok_or_else(|| "No response recorded".to_owned())?;
    let body = response
        .body
        .as_ref()
        .ok_or_else(|| "No response body".to_owned())?;
    Ok(body_view::decode_payload(body, &response.headers)
        .map_err(|error| error.to_string())?
        .bytes)
}

/// 返回解压后的请求正文字节。
pub(crate) fn request_body_bytes(record: &Record) -> Result<Vec<u8>, String> {
    let body = record
        .request
        .body
        .as_ref()
        .ok_or_else(|| "No request body".to_owned())?;
    Ok(body_view::decode_payload(body, &record.request.headers)
        .map_err(|error| error.to_string())?
        .bytes)
}

/// 生成当前目录下用于保存正文的默认文件名。
pub(crate) fn default_save_path(record: &Record, kind: &str) -> PathBuf {
    let id = safe_filename_component(&record.id);
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(format!("reqlog-{id}-{kind}.body"))
}

fn safe_filename_component(text: &str) -> String {
    let sanitized = text
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.is_empty() {
        "record".to_owned()
    } else {
        sanitized
    }
}

/// 将字节写入指定路径。
pub(crate) fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use crate::record::{
        ConnectionType, Direction, RecordState, RequestData, ResponseData, Timing,
    };

    fn body(bytes: &[u8]) -> Body {
        Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        }
    }

    fn header(name: &str, value: &str) -> Header {
        Header {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn record() -> Record {
        Record {
            id: "rec-1".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/path".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Completed,
            timing: Timing {
                request_sent_ms: Some(1),
                response_headers_ms: Some(2),
                completed_ms: Some(3),
            },
            connection: None,
            request: RequestData {
                method: "POST".to_owned(),
                headers: vec![header("Content-Type", "text/plain")],
                body: Some(body(b"hello")),
            },
            response: Some(ResponseData {
                status_code: 200,
                headers: vec![header("Content-Type", "application/json")],
                body: Some(body(br#"{"ok":true}"#)),
            }),
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn copies_bodies_headers_and_exchange_text() {
        let record = record();
        assert_eq!(response_body_for_copy(&record).unwrap(), r#"{"ok":true}"#);
        assert_eq!(request_body_for_copy(&record).unwrap(), "hello");
        assert_eq!(
            response_headers_text(&record).unwrap(),
            "HTTP/1.1 200\nContent-Type: application/json\n"
        );
        let exchange = exchange_text(&record);
        assert!(exchange.contains("POST http://example.com/path HTTP/1.1"));
        assert!(exchange.contains("hello"));
        assert!(exchange.contains("HTTP/1.1 200"));
        assert!(exchange.contains(r#"{"ok":true}"#));
    }

    #[test]
    fn binary_body_copy_is_rejected() {
        let mut record = record();
        let response = record.response.as_mut().unwrap();
        response.headers = vec![header("Content-Type", "application/octet-stream")];
        response.body = Some(body(&[0, 1, 2]));
        assert!(
            response_body_for_copy(&record)
                .unwrap_err()
                .contains("binary")
        );
    }

    #[test]
    fn saves_decoded_body_bytes_to_file() {
        let record = record();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("response.body");
        let bytes = response_body_bytes(&record).unwrap();
        write_bytes(&path, &bytes).unwrap();
        assert_eq!(fs::read(&path).unwrap(), br#"{"ok":true}"#);
        assert_eq!(request_body_bytes(&record).unwrap(), b"hello");
    }

    #[test]
    fn default_save_path_sanitizes_record_id() {
        let mut record = record();
        record.id = "../weird/id".to_owned();
        let path = default_save_path(&record, "response");
        let name = path.file_name().unwrap().to_string_lossy();
        assert_eq!(name, "reqlog-.._weird_id-response.body");
    }
}
