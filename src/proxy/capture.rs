use std::collections::{HashMap, VecDeque};
use std::future::{Future, ready};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use hudsucker::futures::{Sink, Stream};
use hudsucker::tokio_tungstenite::tungstenite::{self, Message};
use hudsucker::{
    Body, HttpContext, HttpHandler, RequestOrResponse, WebSocketContext, WebSocketHandler,
    hyper::Method, hyper::Request, hyper::Response, hyper::StatusCode, hyper::Uri,
};
use hyper::header::{HeaderName, HeaderValue, UPGRADE};
use hyper_util::client::legacy::Error as UpstreamError;

use crate::config::limits::MAX_WEBSOCKET_MESSAGES;
use crate::config::{SSL_ACTION, SslAction};
use crate::proxy::activity::ProxyActivity;
use crate::proxy::body_capture::{BodyPart, BodyState, capture_hudsucker_body};
use crate::proxy::websocket_bridge::{UPSTREAM_AUTHORITY_HEADER, UPSTREAM_SCHEME_HEADER};
use crate::proxy::{absolute_url, http_version, new_record_id, record_headers, timestamp_now};
use crate::record::{
    ConnectionType, Direction, Phase, Record, RecordError, RecordState, RequestData, ResponseData,
    Timing, WebSocketData, WebSocketDirection, WebSocketMessage, WebSocketMessageKind,
};
use crate::session::{LiveSession, RecordToken};

pub(super) struct CaptureContext {
    pub(super) session: Arc<LiveSession>,
    pub(super) body_limit: u64,
    pub(super) activity: ProxyActivity,
    websocket_bridge: Option<SocketAddr>,
    websocket_handshakes: Mutex<HashMap<SocketAddr, VecDeque<PendingWebSocket>>>,
}

impl CaptureContext {
    /// 创建共享的抓包上下文与空的 WebSocket 握手待匹配表。
    pub(super) fn new(
        session: Arc<LiveSession>,
        body_limit: u64,
        websocket_bridge: Option<SocketAddr>,
        activity: ProxyActivity,
    ) -> Self {
        Self {
            session,
            body_limit,
            activity,
            websocket_bridge,
            websocket_handshakes: Mutex::new(HashMap::new()),
        }
    }

    fn register_websocket(&self, client_addr: SocketAddr, pending: PendingWebSocket) {
        let mut handshakes = self
            .websocket_handshakes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        handshakes
            .entry(client_addr)
            .or_default()
            .push_back(pending);
    }

    fn take_websocket(&self, client_addr: SocketAddr) -> Option<PendingWebSocket> {
        let mut handshakes = self
            .websocket_handshakes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let pending = handshakes.get_mut(&client_addr)?.pop_front()?;
        if handshakes.get(&client_addr).is_some_and(VecDeque::is_empty) {
            handshakes.remove(&client_addr);
        }
        Some(pending)
    }
}

struct PendingWebSocket {
    token: RecordToken,
    started: Instant,
}

#[derive(Clone)]
pub struct CaptureHandler {
    context: Arc<CaptureContext>,
    current: Option<ActiveRecord>,
}

#[derive(Clone)]
struct ActiveRecord {
    token: RecordToken,
    started: Instant,
}

impl CaptureHandler {
    pub fn new(context: Arc<CaptureContext>) -> Self {
        Self {
            context,
            current: None,
        }
    }

    /// 处理正向代理请求：CONNECT 转为隧道记录，WebSocket 创建握手记录，未录制时直接放行，其余请求创建记录并开始正文捕获。
    fn on_request(&mut self, ctx: &HttpContext, req: Request<Body>) -> RequestOrResponse {
        self.context
            .activity
            .record_forward_request(ctx.client_addr);
        if req.method() == Method::CONNECT {
            self.record_tunnel(ctx, &req);
            return req.into();
        }
        if is_websocket_upgrade(&req) {
            if self.context.session.recording() {
                self.start_websocket(ctx, &req);
            }
            if let Some(bridge) = self.context.websocket_bridge {
                return Self::rewrite_websocket_request(req, bridge).into();
            }
            return req.into();
        }
        if !self.context.session.recording() {
            return req.into();
        }

        let started = Instant::now();
        let request_url = absolute_url(req.uri(), req.headers(), "http");
        let record = Record {
            id: new_record_id(),
            started_at: timestamp_now(),
            http_version: http_version(req.version()),
            client_addr: ctx.client_addr.to_string(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: request_url.clone(),
            upstream_url: Some(request_url),
            host_rewrite: None,
            state: RecordState::Pending,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: req.method().as_str().to_owned(),
                headers: record_headers(req.headers()),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        };
        let Some(token) = self.context.session.start_record(record) else {
            return req.into();
        };
        self.current = Some(ActiveRecord {
            token: token.clone(),
            started,
        });

        let (parts, body) = req.into_parts();
        let state = BodyState::new(
            Arc::clone(&self.context.session),
            token,
            BodyPart::Request,
            self.context.body_limit,
            started,
        );
        let body = capture_hudsucker_body(body, state);
        Request::from_parts(parts, body).into()
    }

    /// 创建等待升级完成的 WebSocket 握手记录，并登记它与随后的 WebSocket 消息流的对应关系。
    fn start_websocket(&self, ctx: &HttpContext, req: &Request<Body>) {
        let started = Instant::now();
        let request_url = absolute_url(req.uri(), req.headers(), "http");
        let record = Record {
            id: new_record_id(),
            started_at: timestamp_now(),
            http_version: http_version(req.version()),
            client_addr: ctx.client_addr.to_string(),
            direction: Direction::Forward,
            connection_type: ConnectionType::WebSocket,
            client_request_url: request_url.clone(),
            upstream_url: Some(request_url),
            host_rewrite: None,
            state: RecordState::Pending,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: req.method().as_str().to_owned(),
                headers: record_headers(req.headers()),
                body: None,
            },
            response: None,
            error: None,
            websocket: Some(WebSocketData::default()),
        };
        let Some(token) = self.context.session.start_record(record) else {
            return;
        };
        // Hudsucker 分别为客户端到服务端、服务端到客户端各启动一个 WebSocket handler。
        let pending = PendingWebSocket {
            token: token.clone(),
            started,
        };
        self.context.register_websocket(ctx.client_addr, pending);
        self.context
            .register_websocket(ctx.client_addr, PendingWebSocket { token, started });
    }

    /// 将 WebSocket 请求改写到本机桥接器，并附带真实目标信息。
    fn rewrite_websocket_request(mut req: Request<Body>, bridge: SocketAddr) -> Request<Body> {
        let Some(authority) = req.uri().authority() else {
            return req;
        };
        let scheme = match req.uri().scheme_str() {
            Some("https" | "wss") => "wss",
            _ => "ws",
        };
        let default_port = if scheme == "wss" { 443 } else { 80 };
        let target_authority = format!(
            "{}:{}",
            authority.host(),
            authority.port_u16().unwrap_or(default_port)
        );
        let path = req
            .uri()
            .path_and_query()
            .map(|path| path.as_str())
            .unwrap_or("/");
        let Ok(local_uri) = format!("http://{bridge}{path}").parse::<Uri>() else {
            return req;
        };
        let Ok(authority_value) = HeaderValue::from_str(&target_authority) else {
            return req;
        };
        req.headers_mut().insert(
            HeaderName::from_static(UPSTREAM_SCHEME_HEADER),
            HeaderValue::from_static(scheme),
        );
        req.headers_mut().insert(
            HeaderName::from_static(UPSTREAM_AUTHORITY_HEADER),
            authority_value,
        );
        *req.uri_mut() = local_uri;
        req
    }

    /// 在录制开启且 CONNECT 目标按 SSL 策略走隧道时，写入一条状态为 200 的已完成隧道记录。
    fn record_tunnel(&self, ctx: &HttpContext, req: &Request<Body>) {
        if !self.context.session.recording() {
            return;
        }
        if connect_host(req).is_none() {
            return;
        }
        if SSL_ACTION != SslAction::Tunnel {
            return;
        }
        let Some(authority) = req.uri().authority() else {
            return;
        };
        let url = format!("https://{}", authority.as_str());
        let record = Record {
            id: new_record_id(),
            started_at: timestamp_now(),
            http_version: http_version(req.version()),
            client_addr: ctx.client_addr.to_string(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Tunnel,
            client_request_url: url.clone(),
            upstream_url: Some(url),
            host_rewrite: None,
            state: RecordState::Pending,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: req.method().as_str().to_owned(),
                headers: record_headers(req.headers()),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        };
        let Some(token) = self.context.session.start_record(record) else {
            return;
        };
        self.context.session.commit_record(&token, |record| {
            record.timing.request_sent_ms = Some(0);
            record.timing.response_headers_ms = Some(0);
            record.timing.completed_ms = Some(0);
            record.response = Some(ResponseData {
                status_code: 200,
                headers: Vec::new(),
                body: None,
            });
            record.state = RecordState::Completed;
        });
    }

    /// 为当前活动记录写入响应状态码与响应头，并包装响应正文以继续捕获。
    fn on_response(&mut self, res: Response<Body>) -> Response<Body> {
        let Some(active) = self.current.take() else {
            return res;
        };
        let (parts, body) = res.into_parts();
        let elapsed = elapsed_ms(active.started);
        let status_code = parts.status.as_u16();
        let headers = record_headers(&parts.headers);
        self.context.session.commit_record(&active.token, |record| {
            record.timing.response_headers_ms = Some(elapsed);
            record.response = Some(ResponseData {
                status_code,
                headers,
                body: None,
            });
        });

        let state = BodyState::new(
            Arc::clone(&self.context.session),
            active.token,
            BodyPart::Response,
            self.context.body_limit,
            active.started,
        );
        let body = capture_hudsucker_body(body, state);
        Response::from_parts(parts, body)
    }

    /// 将上游请求失败记为 502 错误记录，并返回 502 响应。
    fn on_error(&mut self, error: UpstreamError) -> Response<Body> {
        if let Some(active) = self.current.take() {
            let elapsed = elapsed_ms(active.started);
            let message = format!("Upstream request failed: {error}");
            self.context.session.commit_record(&active.token, |record| {
                record.timing.completed_ms = Some(elapsed);
                record.state = RecordState::Error;
                record.response = Some(ResponseData {
                    status_code: 502,
                    headers: Vec::new(),
                    body: None,
                });
                record.error = Some(RecordError {
                    message,
                    phase: Some(Phase::RequestSent),
                });
            });
        }
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::BAD_GATEWAY;
        response
    }

    fn should_decrypt_connect(&self, req: &Request<Body>) -> bool {
        SSL_ACTION == SslAction::Decrypt && connect_host(req).is_some()
    }
}

impl HttpHandler for CaptureHandler {
    fn handle_request(
        &mut self,
        ctx: &HttpContext,
        req: Request<Body>,
    ) -> impl Future<Output = RequestOrResponse> + Send {
        ready(self.on_request(ctx, req))
    }

    fn handle_response(
        &mut self,
        _ctx: &HttpContext,
        res: Response<Body>,
    ) -> impl Future<Output = Response<Body>> + Send {
        ready(self.on_response(res))
    }

    fn handle_error(
        &mut self,
        _ctx: &HttpContext,
        err: UpstreamError,
    ) -> impl Future<Output = Response<Body>> + Send {
        ready(self.on_error(err))
    }

    fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        req: &Request<Body>,
    ) -> impl Future<Output = bool> + Send {
        ready(self.should_decrypt_connect(req))
    }
}

struct ActiveWebSocket {
    token: RecordToken,
    started: Instant,
    direction: WebSocketDirection,
}

/// 在转发 WebSocket 消息的同时，将消息写入对应的 WebSocket 握手记录。
#[derive(Clone)]
pub(super) struct CaptureWebSocketHandler {
    context: Arc<CaptureContext>,
}

impl CaptureWebSocketHandler {
    /// 创建共享抓包上下文的 WebSocket 消息处理器。
    pub(super) fn new(context: Arc<CaptureContext>) -> Self {
        Self { context }
    }

    /// 将一条消息追加到当前 WebSocket 记录；超过消息数量上限后标记为已截断。
    fn record_message(&self, active: &ActiveWebSocket, message: &Message) {
        if !self.context.session.recording() {
            return;
        }
        let (kind, bytes, close_code) = websocket_message_parts(message);
        let payload = websocket_message_body(bytes, self.context.body_limit);
        let captured = WebSocketMessage {
            elapsed_ms: elapsed_ms(active.started),
            direction: active.direction,
            kind,
            payload,
            close_code,
        };
        self.context.session.update_record(&active.token, |record| {
            let Some(websocket) = record.websocket.as_mut() else {
                return;
            };
            if websocket.messages.len() >= MAX_WEBSOCKET_MESSAGES {
                websocket.truncated = true;
                return;
            }
            websocket.messages.push(captured);
        });
    }

    /// 将握手记录标记为 101 Switching Protocols，并等待后续消息写入。
    fn complete_handshake(&self, active: &ActiveWebSocket) {
        let elapsed = elapsed_ms(active.started);
        self.context.session.commit_record(&active.token, |record| {
            record.response = Some(ResponseData {
                status_code: 101,
                headers: Vec::new(),
                body: None,
            });
            record.timing.response_headers_ms = Some(elapsed);
            record.state = RecordState::Completed;
        });
    }

    /// 将 WebSocket 收发失败写入记录，并标记连接为错误状态。
    fn fail(&self, active: Option<&ActiveWebSocket>, message: String) {
        if let Some(active) = active {
            let elapsed = elapsed_ms(active.started);
            self.context.session.commit_record(&active.token, |record| {
                record.state = RecordState::Error;
                record.timing.completed_ms = Some(elapsed);
                record.error = Some(RecordError {
                    message,
                    phase: None,
                });
            });
        }
    }
}

impl WebSocketHandler for CaptureWebSocketHandler {
    /// 转发双向 WebSocket 消息并逐个记录；握手完成后写入 101 响应，连接结束时写入完成时间。
    async fn handle_websocket(
        self,
        ctx: WebSocketContext,
        mut stream: impl Stream<Item = Result<Message, tungstenite::Error>> + Unpin + Send + 'static,
        mut sink: impl Sink<Message, Error = tungstenite::Error> + Unpin + Send + 'static,
    ) {
        let (client_addr, direction) = websocket_context_parts(&ctx);
        let active = self
            .context
            .take_websocket(client_addr)
            .map(|pending| ActiveWebSocket {
                token: pending.token,
                started: pending.started,
                direction,
            });
        if let Some(active) = &active {
            self.complete_handshake(active);
        }

        while let Some(item) = stream.next().await {
            match item {
                Ok(message) => {
                    if let Some(active) = &active {
                        self.record_message(active, &message);
                    }
                    if let Err(error) = sink.send(message).await {
                        if !matches!(error, tungstenite::Error::ConnectionClosed) {
                            self.fail(active.as_ref(), format!("WebSocket send error: {error}"));
                        }
                        break;
                    }
                }
                Err(error) => {
                    self.fail(active.as_ref(), format!("WebSocket receive error: {error}"));
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
        }

        if let Some(active) = &active {
            let elapsed = elapsed_ms(active.started);
            self.context.session.commit_record(&active.token, |record| {
                record.timing.completed_ms = Some(elapsed);
            });
        }
    }
}

fn websocket_context_parts(ctx: &WebSocketContext) -> (SocketAddr, WebSocketDirection) {
    match ctx {
        WebSocketContext::ClientToServer { src, .. } => (*src, WebSocketDirection::ClientToServer),
        WebSocketContext::ServerToClient { dst, .. } => (*dst, WebSocketDirection::ServerToClient),
    }
}

fn websocket_message_parts(message: &Message) -> (WebSocketMessageKind, &[u8], Option<u16>) {
    match message {
        Message::Text(text) => (WebSocketMessageKind::Text, text.as_str().as_bytes(), None),
        Message::Binary(bytes) => (WebSocketMessageKind::Binary, bytes.as_ref(), None),
        Message::Ping(bytes) => (WebSocketMessageKind::Ping, bytes.as_ref(), None),
        Message::Pong(bytes) => (WebSocketMessageKind::Pong, bytes.as_ref(), None),
        Message::Close(Some(frame)) => (
            WebSocketMessageKind::Close,
            frame.reason.as_str().as_bytes(),
            Some(u16::from(&frame.code)),
        ),
        Message::Close(None) => (WebSocketMessageKind::Close, b"", None),
        Message::Frame(frame) => (WebSocketMessageKind::Other, frame.payload(), None),
    }
}

fn websocket_message_body(bytes: &[u8], limit: u64) -> crate::record::Body {
    let captured_bytes = usize::try_from(limit)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    crate::record::Body {
        data_base64: STANDARD.encode(&bytes[..captured_bytes]),
        captured_bytes: captured_bytes as u64,
        total_bytes: Some(bytes.len() as u64),
        truncated: captured_bytes < bytes.len(),
    }
}

fn connect_host(req: &Request<Body>) -> Option<String> {
    req.uri()
        .authority()
        .map(|authority| authority.host().to_owned())
}

fn is_websocket_upgrade(req: &Request<Body>) -> bool {
    req.headers()
        .get(UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
