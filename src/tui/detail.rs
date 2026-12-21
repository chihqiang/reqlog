use std::io::{self, Write};

use thiserror::Error;

use crate::record::{
    Body, ConnectionType, Header, Record, RecordState, WebSocketDirection, WebSocketMessage,
};

use super::{body_view, structured};

/// 将捕获到的记录详情渲染为终端文本时引发的错误。
#[derive(Debug, Error)]
pub(crate) enum DetailError {
    /// 捕获的正文数据格式错误。
    #[error("Failed to decode captured body: {0}")]
    Body(#[from] crate::record::BodyError),
    /// 写入纯文本输出失败。
    #[error("Failed to write output: {0}")]
    Output(#[from] io::Error),
}

/// 详情界面的一个面板。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DetailPane {
    /// 记录摘要、耗时、连接和错误信息。
    Overview,
    /// 请求行、请求头、Cookie 和正文。
    Request,
    /// 响应状态、响应头、Cookie 和正文。
    Response,
    /// 解析后的查询参数、Cookie、表单、multipart 各部分和 JSON/标记语言。
    Structured,
    /// WebSocket 会话中的消息列表。
    WebSocket,
}

impl DetailPane {
    /// 按标签页顺序排列的所有详情面板。
    pub(crate) const ALL: [Self; 5] = [
        Self::Overview,
        Self::Request,
        Self::Response,
        Self::Structured,
        Self::WebSocket,
    ];

    /// 返回下一个面板，到达末尾后回到第一个。
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Overview => Self::Request,
            Self::Request => Self::Response,
            Self::Response => Self::Structured,
            Self::Structured => Self::WebSocket,
            Self::WebSocket => Self::Overview,
        }
    }

    /// 返回标签栏显示的完整标签文本；禁用的 WebSocket 标签附带 `(n/a)`。
    pub(crate) const fn tab_label(self, disabled: bool) -> &'static str {
        match self {
            Self::Overview => " Overview ",
            Self::Request => " Request ",
            Self::Response => " Response ",
            Self::Structured => " Structured ",
            Self::WebSocket if disabled => " WebSocket (n/a) ",
            Self::WebSocket => " WebSocket ",
        }
    }

    /// 返回上一个面板，到达开头后回到最后一个。
    pub(crate) const fn previous(self) -> Self {
        match self {
            Self::Overview => Self::WebSocket,
            Self::Request => Self::Overview,
            Self::Response => Self::Request,
            Self::Structured => Self::Response,
            Self::WebSocket => Self::Structured,
        }
    }
}

/// WebSocket 消息方向过滤条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WebSocketFilter {
    /// 显示全部消息。
    #[default]
    All,
    /// 只显示客户端发往服务端的消息。
    ClientToServer,
    /// 只显示服务端发往客户端的消息。
    ServerToClient,
}

impl WebSocketFilter {
    /// 切换到下一个过滤条件。
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::All => Self::ClientToServer,
            Self::ClientToServer => Self::ServerToClient,
            Self::ServerToClient => Self::All,
        }
    }

    /// 当前过滤条件的显示文本。
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::ClientToServer => "client → server",
            Self::ServerToClient => "server → client",
        }
    }

    /// 判断消息方向是否匹配当前过滤条件。
    pub(crate) const fn matches(self, direction: WebSocketDirection) -> bool {
        match self {
            Self::All => true,
            Self::ClientToServer => matches!(direction, WebSocketDirection::ClientToServer),
            Self::ServerToClient => matches!(direction, WebSocketDirection::ServerToClient),
        }
    }
}

/// 详情面板渲染选项；目前用于 WebSocket 面板的方向过滤和帧选中标记。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DetailRenderOptions {
    /// WebSocket 消息方向过滤条件。
    pub(crate) websocket_filter: WebSocketFilter,
    /// 当前选中的 WebSocket 消息原始下标（从 0 开始）。
    pub(crate) websocket_selected: Option<usize>,
}

/// 为 `record` 渲染一个详情面板（测试使用默认渲染选项）。
#[cfg(test)]
pub(crate) fn write_pane<W: Write>(
    writer: &mut W,
    record: &Record,
    pane: DetailPane,
) -> Result<(), DetailError> {
    write_pane_with_options(writer, record, pane, DetailRenderOptions::default())
}

/// 按给定渲染选项为 `record` 渲染一个详情面板。
pub(crate) fn write_pane_with_options<W: Write>(
    writer: &mut W,
    record: &Record,
    pane: DetailPane,
    options: DetailRenderOptions,
) -> Result<(), DetailError> {
    match pane {
        DetailPane::Overview => write_overview(writer, record),
        DetailPane::Request => write_request(writer, record),
        DetailPane::Response => write_response(writer, record),
        DetailPane::Structured => write_structured(writer, record),
        DetailPane::WebSocket => write_websocket(writer, record, options),
    }
}

/// 返回单条 WebSocket 消息负载的展示文本（文本解码结果或二进制十六进制预览）。
pub(crate) fn websocket_payload_text(message: &WebSocketMessage) -> Result<String, DetailError> {
    Ok(body_view::render(&message.payload, &[])?.content)
}

/// 输出记录摘要、时间线里程碑、上游连接信息和错误详情。
fn write_overview<W: Write>(writer: &mut W, record: &Record) -> Result<(), DetailError> {
    writeln!(writer, "Record: {}", record.id)?;
    writeln!(writer, "State: {}", record.state)?;
    writeln!(writer, "Started: {}", record.started_at)?;
    writeln!(
        writer,
        "Duration: {}",
        format_optional_ms(record.timing.completed_ms)
    )?;
    writeln!(writer, "Direction: {}", record.direction)?;
    writeln!(writer, "Connection type: {}", record.connection_type)?;
    writeln!(writer, "Client address: {}", record.client_addr)?;
    writeln!(writer, "HTTP version: {}", record.http_version)?;
    writeln!(writer, "Method: {}", record.request.method)?;
    writeln!(writer, "Client URL: {}", record.client_request_url)?;
    writeln!(
        writer,
        "Upstream URL: {}",
        record.upstream_url.as_deref().unwrap_or("not recorded")
    )?;
    write_host_rewrite(writer, record)?;

    writeln!(writer)?;
    writeln!(writer, "Timeline")?;
    writeln!(writer, "  0 ms  request entered")?;
    write_milestone(writer, record.timing.request_sent_ms, "request sent")?;
    write_milestone(
        writer,
        record.timing.response_headers_ms,
        "response headers (TTFB)",
    )?;
    let completion_label = match record.state {
        RecordState::Error => "error occurred",
        RecordState::Pending | RecordState::Completed => "response complete",
    };
    write_milestone(writer, record.timing.completed_ms, completion_label)?;

    writeln!(writer)?;
    writeln!(writer, "Upstream connection")?;
    match record.connection {
        Some(connection) if connection.reused => {
            writeln!(writer, "  reused (connect/TLS not applicable)")?;
        }
        Some(connection) => {
            writeln!(writer, "  new connection")?;
            writeln!(
                writer,
                "  connect: {}",
                format_optional_ms(connection.connect_ms)
            )?;
            writeln!(
                writer,
                "  TLS handshake: {}",
                format_optional_ms(connection.tls_ms)
            )?;
        }
        None => {
            writeln!(writer, "  not recorded")?;
        }
    }

    writeln!(writer)?;
    writeln!(writer, "Error")?;
    match &record.error {
        Some(error) => {
            writeln!(writer, "  Message: {}", error.message)?;
            match error.phase {
                Some(phase) => writeln!(writer, "  Phase: {phase}")?,
                None => writeln!(writer, "  Phase: unknown")?,
            }
        }
        None if record.state == RecordState::Error => {
            writeln!(writer, "  error details not recorded")?;
        }
        None => {
            writeln!(writer, "  none")?;
        }
    }
    Ok(())
}

/// 输出请求行、HTTP 版本、客户端与上游 URL、Host 重写、请求头和请求正文。
fn write_request<W: Write>(writer: &mut W, record: &Record) -> Result<(), DetailError> {
    writeln!(writer, "Request")?;
    writeln!(
        writer,
        "  {} {}",
        record.request.method, record.client_request_url
    )?;
    writeln!(writer, "HTTP version: {}", record.http_version)?;
    writeln!(writer, "Client URL: {}", record.client_request_url)?;
    writeln!(
        writer,
        "Upstream URL: {}",
        record.upstream_url.as_deref().unwrap_or("not recorded")
    )?;
    write_host_rewrite(writer, record)?;
    write_headers(writer, &record.request.headers)?;
    write_body_section(
        writer,
        "Request body",
        record.request.body.as_ref(),
        &record.request.headers,
    )
}

fn write_host_rewrite<W: Write>(writer: &mut W, record: &Record) -> Result<(), DetailError> {
    match &record.host_rewrite {
        Some(rewrite) => writeln!(
            writer,
            "Host rewrite: client \"{}\" -> upstream \"{}\"",
            rewrite.client_host, rewrite.upstream_host
        )?,
        None => writeln!(writer, "Host rewrite: none")?,
    }
    Ok(())
}

/// 输出响应状态、响应头和响应正文；尚未收到响应时只写出未接收提示。
fn write_response<W: Write>(writer: &mut W, record: &Record) -> Result<(), DetailError> {
    let Some(response) = &record.response else {
        writeln!(writer, "Response: not received")?;
        return Ok(());
    };
    writeln!(writer, "Response")?;
    writeln!(writer, "Status: {}", response.status_code)?;
    write_headers(writer, &response.headers)?;
    write_body_section(
        writer,
        "Response body",
        response.body.as_ref(),
        &response.headers,
    )
}

fn write_structured<W: Write>(writer: &mut W, record: &Record) -> Result<(), DetailError> {
    let text = structured::structured_text(record)?;
    writer.write_all(text.as_bytes())?;
    if !text.is_empty() && !text.ends_with('\n') {
        writeln!(writer)?;
    }
    Ok(())
}

/// 输出 WebSocket 会话中的消息方向、类型、负载及截断提示，可按方向过滤并标记选中帧。
fn write_websocket<W: Write>(
    writer: &mut W,
    record: &Record,
    options: DetailRenderOptions,
) -> Result<(), DetailError> {
    if record.connection_type != ConnectionType::WebSocket {
        writeln!(writer, "WebSocket: not a WebSocket connection")?;
        return Ok(());
    }
    let Some(websocket) = &record.websocket else {
        writeln!(writer, "WebSocket: no messages recorded")?;
        return Ok(());
    };
    let total = websocket.messages.len();
    let filtered = websocket
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| options.websocket_filter.matches(message.direction))
        .collect::<Vec<_>>();
    if options.websocket_filter == WebSocketFilter::All {
        writeln!(writer, "WebSocket messages: {total}")?;
    } else {
        writeln!(
            writer,
            "WebSocket messages: {} of {total}  (direction: {})",
            filtered.len(),
            options.websocket_filter.label()
        )?;
    }
    if websocket.truncated {
        writeln!(
            writer,
            "Recording stopped after the maximum number of message entries."
        )?;
    }
    if filtered.is_empty() {
        writeln!(writer)?;
        writeln!(writer, "(no messages match this direction filter)")?;
        return Ok(());
    }
    for &(index, message) in &filtered {
        writeln!(writer)?;
        if options.websocket_selected == Some(index) {
            write!(writer, "> ")?;
        }
        writeln!(
            writer,
            "#{}  {} ms  {}  {}",
            index + 1,
            message.elapsed_ms,
            message.direction,
            message.kind
        )?;
        if let Some(code) = message.close_code {
            writeln!(writer, "Close code: {code}")?;
        }
        let total = message
            .payload
            .total_bytes
            .unwrap_or(message.payload.captured_bytes);
        writeln!(
            writer,
            "Payload: {} of {total} bytes captured{}",
            message.payload.captured_bytes,
            if message.payload.truncated {
                " (truncated)"
            } else {
                ""
            }
        )?;
        let rendered = body_view::render(&message.payload, &[])?;
        if rendered.content.is_empty() {
            writeln!(writer, "(empty payload)")?;
        } else {
            write!(writer, "{}", rendered.content)?;
            if !rendered.content.ends_with('\n') {
                writeln!(writer)?;
            }
        }
        for note in rendered.notes {
            writeln!(writer, "Note: {note}")?;
        }
    }
    Ok(())
}

fn write_headers<W: Write>(writer: &mut W, headers: &[Header]) -> Result<(), DetailError> {
    writeln!(writer, "Headers:")?;
    if headers.is_empty() {
        writeln!(writer, "  (none)")?;
    } else {
        for header in headers {
            writeln!(writer, "  {}: {}", header.name, header.value)?;
        }
    }
    Ok(())
}

/// 输出正文类型与大小描述、正文内容或二进制预览提示，以及解码和回退说明。
fn write_body_section<W: Write>(
    writer: &mut W,
    label: &str,
    body: Option<&Body>,
    headers: &[Header],
) -> Result<(), DetailError> {
    let Some(body) = body else {
        writeln!(writer, "{label}: none")?;
        return Ok(());
    };

    let view = structured::analyze_body_display(body, headers)?;
    let mut description = format!("{} bytes captured", body.captured_bytes);
    match body.total_bytes {
        Some(total) => description.push_str(&format!(", {total} bytes total")),
        None => description.push_str(", total unknown"),
    }
    if body.truncated {
        description.push_str(", truncated");
    }
    writeln!(writer, "{label} [{}]: {description}", view.kind.label())?;

    if view.display.is_empty() {
        writeln!(writer, "(empty)")?;
    } else {
        if view.binary {
            writeln!(writer, "Binary preview:")?;
        }
        write!(writer, "{}", view.display)?;
        if !view.display.ends_with('\n') {
            writeln!(writer)?;
        }
    }
    for note in view.notes {
        writeln!(writer, "Note: {note}")?;
    }
    Ok(())
}

fn write_milestone<W: Write>(
    writer: &mut W,
    time_ms: Option<u64>,
    label: &str,
) -> Result<(), DetailError> {
    match time_ms {
        Some(ms) => writeln!(writer, "  {ms} ms  {label}")?,
        None => writeln!(writer, "  not recorded  {label}")?,
    }
    Ok(())
}

fn format_optional_ms(value: Option<u64>) -> String {
    match value {
        Some(ms) => format!("{ms} ms"),
        None => "not recorded".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use crate::record::{
        ConnectionType, Direction, RequestData, ResponseData, Timing, WebSocketData,
        WebSocketDirection, WebSocketMessage, WebSocketMessageKind,
    };

    use super::*;

    fn sample_record() -> Record {
        Record {
            id: "rec-1".to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/path".to_owned(),
            upstream_url: Some("http://example.com/path".to_owned()),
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
                headers: vec![Header {
                    name: "Accept".to_owned(),
                    value: "*/*".to_owned(),
                }],
                body: None,
            },
            response: Some(ResponseData {
                status_code: 200,
                headers: vec![Header {
                    name: "Content-Type".to_owned(),
                    value: "text/plain".to_owned(),
                }],
                body: None,
            }),
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn detail_contains_required_sections() {
        let record = sample_record();
        let mut text = Vec::new();
        for pane in DetailPane::ALL {
            write_pane(&mut text, &record, pane).unwrap();
        }
        let text = String::from_utf8(text).unwrap();

        assert!(text.contains("Record: rec-1"));
        assert!(text.contains("Client address: 127.0.0.1:50000"));
        assert!(text.contains("HTTP version: HTTP/1.1"));
        assert!(text.contains("Timeline"));
        assert!(text.contains("response headers (TTFB)"));
        assert!(text.contains("Request"));
        assert!(text.contains("Response"));
        assert!(text.contains("Status: 200"));
    }

    #[test]
    fn panes_cycle_through_all_views() {
        let mut pane = DetailPane::Overview;
        for expected in [
            DetailPane::Request,
            DetailPane::Response,
            DetailPane::Structured,
            DetailPane::WebSocket,
            DetailPane::Overview,
        ] {
            pane = pane.next();
            assert_eq!(pane, expected);
        }
        let mut pane = DetailPane::Overview;
        for expected in [
            DetailPane::WebSocket,
            DetailPane::Structured,
            DetailPane::Response,
            DetailPane::Request,
            DetailPane::Overview,
        ] {
            pane = pane.previous();
            assert_eq!(pane, expected);
        }
    }

    #[test]
    fn request_and_structured_panes_handle_json() {
        let mut record = sample_record();
        let body = br#"{"a":1}"#;
        let body = Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(body),
            captured_bytes: body.len() as u64,
            total_bytes: Some(body.len() as u64),
            truncated: false,
        };
        record.request.headers = vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/json".to_owned(),
        }];
        record.request.body = Some(body);

        let mut request = Vec::new();
        write_pane(&mut request, &record, DetailPane::Request).unwrap();
        let request = String::from_utf8(request).unwrap();
        assert!(request.contains("Request body [JSON]"));
        assert!(request.contains("\n  \"a\": 1\n"));

        let mut structured = Vec::new();
        write_pane(&mut structured, &record, DetailPane::Structured).unwrap();
        let structured = String::from_utf8(structured).unwrap();
        assert!(structured.contains("JSON tree (object, 1 keys)"));
        assert!(structured.contains("\"a\": 1"));
    }

    #[test]
    fn websocket_pane_shows_messages_in_both_directions() {
        let mut record = sample_record();
        record.connection_type = ConnectionType::WebSocket;
        let body = |bytes: &[u8]| Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        };
        record.websocket = Some(WebSocketData {
            messages: vec![
                WebSocketMessage {
                    elapsed_ms: 12,
                    direction: WebSocketDirection::ClientToServer,
                    kind: WebSocketMessageKind::Text,
                    payload: body(b"hello"),
                    close_code: None,
                },
                WebSocketMessage {
                    elapsed_ms: 18,
                    direction: WebSocketDirection::ServerToClient,
                    kind: WebSocketMessageKind::Binary,
                    payload: body(&[0, 1, 2]),
                    close_code: None,
                },
                WebSocketMessage {
                    elapsed_ms: 30,
                    direction: WebSocketDirection::ClientToServer,
                    kind: WebSocketMessageKind::Close,
                    payload: body(b"bye"),
                    close_code: Some(1000),
                },
            ],
            truncated: false,
        });

        let mut text = Vec::new();
        write_pane(&mut text, &record, DetailPane::WebSocket).unwrap();
        let text = String::from_utf8(text).unwrap();

        assert!(text.contains("WebSocket messages: 3"));
        assert!(text.contains("client → server  text"));
        assert!(text.contains("server → client  binary"));
        assert!(text.contains("hello"));
        assert!(text.contains("Close code: 1000"));
        assert!(text.contains("bye"));
    }

    #[test]
    fn websocket_pane_filters_directions_and_marks_selected_frame() {
        let mut record = sample_record();
        record.connection_type = ConnectionType::WebSocket;
        let body = |bytes: &[u8]| Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        };
        record.websocket = Some(WebSocketData {
            messages: vec![
                WebSocketMessage {
                    elapsed_ms: 12,
                    direction: WebSocketDirection::ClientToServer,
                    kind: WebSocketMessageKind::Text,
                    payload: body(b"hello"),
                    close_code: None,
                },
                WebSocketMessage {
                    elapsed_ms: 18,
                    direction: WebSocketDirection::ServerToClient,
                    kind: WebSocketMessageKind::Binary,
                    payload: body(&[0, 1, 2]),
                    close_code: None,
                },
                WebSocketMessage {
                    elapsed_ms: 30,
                    direction: WebSocketDirection::ClientToServer,
                    kind: WebSocketMessageKind::Close,
                    payload: body(b"bye"),
                    close_code: Some(1000),
                },
            ],
            truncated: false,
        });

        let mut client = Vec::new();
        write_pane_with_options(
            &mut client,
            &record,
            DetailPane::WebSocket,
            DetailRenderOptions {
                websocket_filter: WebSocketFilter::ClientToServer,
                websocket_selected: Some(2),
            },
        )
        .unwrap();
        let client = String::from_utf8(client).unwrap();
        assert!(client.contains("WebSocket messages: 2 of 3  (direction: client → server)"));
        assert!(client.contains("> #3  "));
        assert!(!client.contains("#2  "));
        assert!(client.contains("hello"));
        assert!(client.contains("bye"));

        let mut server = Vec::new();
        write_pane_with_options(
            &mut server,
            &record,
            DetailPane::WebSocket,
            DetailRenderOptions {
                websocket_filter: WebSocketFilter::ServerToClient,
                websocket_selected: None,
            },
        )
        .unwrap();
        let server = String::from_utf8(server).unwrap();
        assert!(server.contains("WebSocket messages: 1 of 3  (direction: server → client)"));
        assert!(server.contains("#2  "));
        assert!(!server.contains("hello"));
    }
}
