/// 捕获的 HTTP 正文数据与 base64 校验。
pub mod body;
pub use body::{Body, BodyError};

use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::defs::ContentKind;

/// 一条 HTTP 头，保留顺序与重复的名称。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    /// 头名称。
    pub name: String,
    /// 头值。
    pub value: String,
}

/// 记录被捕获时的方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// 正向代理流量。
    Forward,
    /// 反向代理流量。
    Reverse,
}

impl fmt::Display for Direction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Forward => "forward",
            Self::Reverse => "reverse",
        })
    }
}

/// 为客户端连接记录的传输方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionType {
    /// HTTP 请求（可能是解密后的 HTTPS）。
    Http,
    /// 未解密直接转发的 CONNECT 隧道。
    Tunnel,
    /// WebSocket 握手及消息会话。
    WebSocket,
}

impl fmt::Display for ConnectionType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Http => "HTTP",
            Self::Tunnel => "Tunnel",
            Self::WebSocket => "WebSocket",
        })
    }
}

/// WebSocket 消息的传输方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketDirection {
    /// 客户端发往服务端。
    ClientToServer,
    /// 服务端发往客户端。
    ServerToClient,
}

impl fmt::Display for WebSocketDirection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ClientToServer => "client → server",
            Self::ServerToClient => "server → client",
        })
    }
}

/// WebSocket 消息类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketMessageKind {
    /// UTF-8 文本消息。
    Text,
    /// 二进制消息。
    Binary,
    /// Ping 控制消息。
    Ping,
    /// Pong 控制消息。
    Pong,
    /// 关闭消息。
    Close,
    /// 其他原始帧。
    Other,
}

impl fmt::Display for WebSocketMessageKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Text => "text",
            Self::Binary => "binary",
            Self::Ping => "ping",
            Self::Pong => "pong",
            Self::Close => "close",
            Self::Other => "frame",
        })
    }
}

/// 一条捕获的 WebSocket 消息。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSocketMessage {
    /// 收到消息时距握手开始的毫秒数。
    pub elapsed_ms: u64,
    /// 消息传输方向。
    pub direction: WebSocketDirection,
    /// 消息类型。
    pub kind: WebSocketMessageKind,
    /// 已捕获的负载；Close 消息的负载是关闭原因。
    pub payload: Body,
    /// Close 消息的状态码；其他消息或未提供时为 `None`。
    #[serde(default)]
    pub close_code: Option<u16>,
}

/// 一次 WebSocket 连接的消息记录。
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebSocketData {
    /// 按收发顺序保存的消息。
    pub messages: Vec<WebSocketMessage>,
    /// 是否因为达到消息数量上限而停止记录后续消息。
    pub truncated: bool,
}

/// 捕获记录的生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// 请求仍在进行中。
    Pending,
    /// 请求已成功完成。
    Completed,
    /// 请求失败。
    Error,
}

impl fmt::Display for RecordState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Error => "error",
        })
    }
}

/// 用于报告错误发生位置的捕获阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 请求已进入 reqlog。
    RequestEntered,
    /// 正在建立上游连接。
    UpstreamConnect,
    /// 正在与上游协商 TLS。
    TlsHandshake,
    /// 正在向上游发送请求。
    RequestSent,
    /// 正在等待响应头。
    ResponseHeaders,
    /// 正在读取响应体。
    ResponseComplete,
}

impl fmt::Display for Phase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::RequestEntered => "request entered",
            Self::UpstreamConnect => "upstream connect",
            Self::TlsHandshake => "TLS handshake",
            Self::RequestSent => "request sent",
            Self::ResponseHeaders => "response headers",
            Self::ResponseComplete => "response complete",
        })
    }
}

/// 请求头、请求方法及捕获的请求体。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestData {
    /// HTTP 方法。
    pub method: String,
    /// 按接收顺序排列的请求头。
    pub headers: Vec<Header>,
    /// 捕获的请求体。
    pub body: Option<Body>,
}

/// 响应状态码、响应头及捕获的响应体。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseData {
    /// HTTP 状态码。
    pub status_code: u16,
    /// 按接收顺序排列的响应头。
    pub headers: Vec<Header>,
    /// 捕获的响应体。
    pub body: Option<Body>,
}

/// 反向代理执行的主机替换。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRewrite {
    /// 客户端提供的原始 Host。
    pub client_host: String,
    /// 实际发送给上游的 Host。
    pub upstream_host: String,
}

/// 记录的相对耗时信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    /// 请求完全发送时距请求进入的毫秒数。
    pub request_sent_ms: Option<u64>,
    /// 响应头到达时距请求进入的毫秒数。
    pub response_headers_ms: Option<u64>,
    /// 记录完成或失败时距请求进入的毫秒数。
    pub completed_ms: Option<u64>,
}

/// 可用时的上游连接信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionInfo {
    /// 是否复用了已有的上游连接。
    pub reused: bool,
    /// 建立新连接的耗时，单位为毫秒。
    pub connect_ms: Option<u64>,
    /// TLS 握手的耗时，单位为毫秒。
    pub tls_ms: Option<u64>,
}

/// 记录的失败信息。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordError {
    /// 便于阅读的错误消息。
    pub message: String,
    /// 已知时的失败发生阶段。
    pub phase: Option<Phase>,
}

/// 一次捕获的 HTTP 或 WebSocket 交互。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// 唯一的记录标识符。
    pub id: String,
    /// RFC 3339 格式的开始时间戳。
    pub started_at: String,
    /// HTTP 版本，例如 `HTTP/1.1`。
    pub http_version: String,
    /// 客户端地址，格式为 `IP:port`。
    pub client_addr: String,
    /// 正向或反向代理方向。
    pub direction: Direction,
    /// 客户端侧的连接类型。
    pub connection_type: ConnectionType,
    /// 客户端请求的 URL。
    pub client_request_url: String,
    /// 实际转发给上游的 URL。
    pub upstream_url: Option<String>,
    /// 执行反向代理主机替换时的详情。
    pub host_rewrite: Option<HostRewrite>,
    /// 请求的生命周期状态。
    pub state: RecordState,
    /// 请求处理耗时。
    pub timing: Timing,
    /// 已知时的上游连接与 TLS 耗时。
    pub connection: Option<ConnectionInfo>,
    /// WebSocket 消息；非 WebSocket 记录为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket: Option<WebSocketData>,
    /// 请求数据。
    pub request: RequestData,
    /// 收到响应头时的响应数据。
    pub response: Option<ResponseData>,
    /// 状态为 error 时的错误数据。
    pub error: Option<RecordError>,
}

/// 渲染非 TUI 列表单行所需的字段。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordSummary {
    /// 唯一的记录标识符。
    pub id: String,
    /// RFC 3339 格式的开始时间戳。
    pub started_at: String,
    /// HTTP 方法。
    pub method: String,
    /// 列表中显示的主机与路径。
    pub target: String,
    /// 可解析时不含端口的请求主机。
    pub host: String,
    /// 完整的客户端请求 URL。
    pub url: String,
    /// 已知时的响应状态码。
    pub status: Option<u16>,
    /// 记录的生命周期状态。
    pub state: RecordState,
    /// 客户端侧的连接类型。
    pub connection_type: ConnectionType,
    /// 已知时的内容类别。
    pub content_kind: ContentKind,
    /// 已知时的完成耗时。
    pub duration_ms: Option<u64>,
    /// 存在响应时的响应体大小。
    pub response_size: Option<u64>,
}

impl Record {
    /// 构建列表输出使用的小型摘要。
    pub fn summary(&self) -> RecordSummary {
        let parsed = Url::parse(&self.client_request_url).ok();
        let host = parsed
            .as_ref()
            .and_then(|url| url.host_str())
            .unwrap_or_default()
            .to_owned();
        let target = parsed.as_ref().map_or_else(
            || self.client_request_url.clone(),
            |url| host_and_path(url, &self.client_request_url),
        );
        RecordSummary {
            id: self.id.clone(),
            started_at: self.started_at.clone(),
            method: self.request.method.clone(),
            target,
            host,
            url: self.client_request_url.clone(),
            status: self.response.as_ref().map(|response| response.status_code),
            state: self.state,
            connection_type: self.connection_type,
            content_kind: content_kind(self),
            duration_ms: self.timing.completed_ms,
            response_size: self.response.as_ref().map(|response| {
                response
                    .body
                    .as_ref()
                    .map_or(0, |body| body.total_bytes.unwrap_or(body.captured_bytes))
            }),
        }
    }
}

/// 根据连接类型与响应的 `Content-Type`（缺失时回退到请求头）判断列表内容类别。
fn content_kind(record: &Record) -> ContentKind {
    match record.connection_type {
        ConnectionType::WebSocket => return ContentKind::WebSocket,
        ConnectionType::Tunnel => return ContentKind::Tunnel,
        ConnectionType::Http => {}
    }
    let content_type = record
        .response
        .as_ref()
        .and_then(|response| header_content_type(&response.headers))
        .or_else(|| header_content_type(&record.request.headers));
    content_type.map_or(ContentKind::Unknown, ContentKind::classify)
}

fn header_content_type(headers: &[Header]) -> Option<&str> {
    headers
        .iter()
        .rev()
        .find(|header| header.name.eq_ignore_ascii_case("content-type"))
        .map(|header| header.value.as_str())
}

/// 从已解析的请求 URL 提取列表显示用的 `host[:port]path?query` 形式。
///
/// 结果为空时原样返回输入。
fn host_and_path(parsed: &Url, url: &str) -> String {
    let mut target = parsed.host_str().unwrap_or_default().to_owned();
    if let Some(port) = parsed.port() {
        target.push(':');
        target.push_str(&port.to_string());
    }
    target.push_str(parsed.path());
    if let Some(query) = parsed.query() {
        target.push('?');
        target.push_str(query);
    }
    if target.is_empty() {
        url.to_owned()
    } else {
        target
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    fn sample_record() -> Record {
        Record {
            id: "record-1".to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "https://example.com:8443/a/b?x=1".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Completed,
            timing: Timing {
                request_sent_ms: Some(5),
                response_headers_ms: Some(20),
                completed_ms: Some(30),
            },
            connection: None,
            request: RequestData {
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: None,
            },
            response: Some(ResponseData {
                status_code: 200,
                headers: Vec::new(),
                body: Some(Body {
                    data_base64: STANDARD.encode(b"hello"),
                    captured_bytes: 5,
                    total_bytes: Some(5),
                    truncated: false,
                }),
            }),
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn summary_uses_host_path_and_response_size() {
        let summary = sample_record().summary();

        assert_eq!(summary.target, "example.com:8443/a/b?x=1");
        assert_eq!(summary.status, Some(200));
        assert_eq!(summary.duration_ms, Some(30));
        assert_eq!(summary.response_size, Some(5));
    }

    #[test]
    fn summary_classifies_content_kind_from_response_or_request_type() {
        let mut record = sample_record();
        record.response.as_mut().unwrap().headers = vec![Header {
            name: "content-type".to_owned(),
            value: "application/json; charset=utf-8".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Json);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/vnd.api+json".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Json);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/xml".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Xml);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "text/html; charset=utf-8".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Doc);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/x-www-form-urlencoded".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Form);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "image/png".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Binary);

        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "text/plain".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Text);

        record.response.as_mut().unwrap().headers.clear();
        record.request.headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/json".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::Json);

        record.request.headers.clear();
        assert_eq!(record.summary().content_kind, ContentKind::Unknown);

        record.connection_type = ConnectionType::WebSocket;
        record.response.as_mut().unwrap().headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "text/html".to_owned(),
        }];
        assert_eq!(record.summary().content_kind, ContentKind::WebSocket);

        record.connection_type = ConnectionType::Tunnel;
        assert_eq!(record.summary().content_kind, ContentKind::Tunnel);
    }
}
