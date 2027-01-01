use std::convert::Infallible;
use std::error::Error as StdError;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http_body_util::BodyExt as _;
use http_body_util::Empty;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::{Body as HttpBody, Incoming};
use hyper::header::{HOST, HeaderMap};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use crate::defs::limits::TUNNEL_BUFFER_BYTES;
use crate::defs::policy::UPSTREAM_CONNECT_TIMEOUT;
use crate::proxy::activity::ProxyActivity;
use crate::proxy::body_capture::{BodyPart, BodyState, capture_body_unsync};
use crate::proxy::upstream::{UpstreamConnector, UpstreamProxy, UpstreamStream};
use crate::proxy::{
    ProxyError, absolute_url, build_https_connector, build_upstream_https_connector, http_version,
    new_record_id, record_headers, timestamp_now,
};
use crate::record::{
    ConnectionType, Direction, Phase, Record, RecordError, RecordState, RequestData, ResponseData,
    Timing,
};
use crate::session::{LiveSession, RecordToken, RuntimeMessages};

/// 直通正文的统一错误类型。
type BoxError = Box<dyn StdError + Send + Sync>;
/// 直通代理返回给客户端或发往上游的正文类型。
type ProxyBody = UnsyncBoxBody<Bytes, BoxError>;
type DirectClient = Client<HttpsConnector<HttpConnector>, ProxyBody>;
type UpstreamClient = Client<HttpsConnector<UpstreamConnector>, ProxyBody>;

/// 启动直通代理（不解密 HTTPS，不依赖 CA）所需的配置。
pub struct PassthroughConfig {
    /// 接收捕获记录的实时会话。
    pub session: Arc<LiveSession>,
    /// 每个请求或响应最多捕获的正文字节数。
    pub body_limit: u64,
    /// 是否校验上游 TLS 证书。
    pub verify_tls: bool,
    /// 手动指定的 HTTP 或 SOCKS5 上游代理；为 `None` 时直连目标。
    pub upstream: Option<UpstreamProxy>,
    /// 运行时诊断信息的输出目标。
    pub messages: RuntimeMessages,
    /// 客户端连通性统计。
    pub activity: ProxyActivity,
}

enum OutboundClient {
    Direct(DirectClient),
    Upstream(UpstreamClient),
}

struct PassthroughState {
    session: Arc<LiveSession>,
    body_limit: u64,
    upstream: Option<UpstreamProxy>,
    client: OutboundClient,
    activity: ProxyActivity,
    messages: RuntimeMessages,
}

/// 在已绑定的监听器上启动直通代理。
///
/// CONNECT 请求按隧道转发到目标或上游代理，明文 HTTP 请求照常转发并记录完整请求/响应。
pub fn start_passthrough_proxy(
    listener: TcpListener,
    config: PassthroughConfig,
) -> Result<(), ProxyError> {
    let PassthroughConfig {
        session,
        body_limit,
        verify_tls,
        upstream,
        messages,
        activity,
    } = config;
    let client = match &upstream {
        Some(upstream) => OutboundClient::Upstream(Client::builder(TokioExecutor::new()).build(
            build_upstream_https_connector(verify_tls, upstream.clone())?,
        )),
        None => OutboundClient::Direct(
            Client::builder(TokioExecutor::new()).build(build_https_connector(verify_tls)?),
        ),
    };
    let state = Arc::new(PassthroughState {
        session,
        body_limit,
        upstream,
        client,
        activity,
        messages,
    });

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let _ = stream.set_nodelay(true);
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let state = Arc::clone(&state);
                            async move {
                                Ok::<_, Infallible>(handle_request(request, state, peer).await)
                            }
                        });
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .with_upgrades()
                            .await;
                    });
                }
                Err(error) => {
                    state
                        .messages
                        .push(format!("Passthrough proxy accept failed: {error}"));
                }
            }
        }
    });
    Ok(())
}

async fn handle_request(
    req: Request<Incoming>,
    state: Arc<PassthroughState>,
    client_addr: SocketAddr,
) -> Response<ProxyBody> {
    state.activity.record_forward_request(client_addr);
    if req.method() == Method::CONNECT {
        handle_connect(req, state, client_addr).await
    } else {
        handle_plain(req, state, client_addr).await
    }
}

/// 处理 CONNECT：建立到目标（或经上游代理）的隧道，成功时返回 200 并双向复制字节。
async fn handle_connect(
    mut req: Request<Incoming>,
    state: Arc<PassthroughState>,
    client_addr: SocketAddr,
) -> Response<ProxyBody> {
    let Some(authority) = req.uri().authority().cloned() else {
        return status_response(StatusCode::BAD_REQUEST);
    };
    let host = authority.host().to_owned();
    let port = authority.port_u16().unwrap_or(443);
    let started = Instant::now();
    let token = start_tunnel_record(&state, &req, client_addr, authority.as_str());

    let connection = match &state.upstream {
        Some(upstream) => upstream
            .connect(&host, port)
            .await
            .map(PassthroughTarget::Upstream),
        None => connect_direct(&host, port)
            .await
            .map(PassthroughTarget::Direct),
    };
    let mut target = match connection {
        Ok(target) => target,
        Err(error) => {
            let message = format!("Upstream connect failed: {error}");
            if let Some(token) = token {
                let elapsed = elapsed_ms(started);
                state.session.commit_record(&token, |record| {
                    record.timing.completed_ms = Some(elapsed);
                    record.state = RecordState::Error;
                    record.response = Some(ResponseData {
                        status_code: StatusCode::BAD_GATEWAY.as_u16(),
                        headers: Vec::new(),
                        body: None,
                    });
                    record.error = Some(RecordError {
                        message: message.clone(),
                        phase: Some(Phase::UpstreamConnect),
                    });
                });
            }
            return status_response(StatusCode::BAD_GATEWAY);
        }
    };

    let elapsed = elapsed_ms(started);
    if let Some(token) = token {
        state.session.commit_record(&token, |record| {
            record.timing.request_sent_ms = Some(elapsed);
            record.timing.response_headers_ms = Some(elapsed);
            record.timing.completed_ms = Some(elapsed);
            record.response = Some(ResponseData {
                status_code: StatusCode::OK.as_u16(),
                headers: Vec::new(),
                body: None,
            });
            record.state = RecordState::Completed;
        });
    }

    let on_upgrade = hyper::upgrade::on(&mut req);
    let messages = state.messages.clone();
    let authority_text = authority.to_string();
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                let mut upgraded = TokioIo::new(upgraded);
                if let Err(error) = tokio::io::copy_bidirectional_with_sizes(
                    &mut upgraded,
                    &mut target,
                    TUNNEL_BUFFER_BYTES,
                    TUNNEL_BUFFER_BYTES,
                )
                .await
                {
                    messages.push(format!("CONNECT {authority_text} tunnel error: {error}"));
                }
            }
            Err(error) => {
                messages.push(format!("CONNECT {authority_text} upgrade failed: {error}"));
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .expect("static CONNECT response is valid")
}

/// 处理明文 HTTP 请求：经直连或上游代理转发，并在录制时捕获完整请求与响应。
async fn handle_plain(
    req: Request<Incoming>,
    state: Arc<PassthroughState>,
    client_addr: SocketAddr,
) -> Response<ProxyBody> {
    let started = Instant::now();
    let request_url = absolute_url(req.uri(), req.headers(), "http");
    let Some(target_uri) = outbound_uri(req.uri(), req.headers()) else {
        return status_response(StatusCode::BAD_REQUEST);
    };

    let token = if state.session.recording() {
        start_http_record(&state, &req, client_addr, request_url)
    } else {
        None
    };

    let (mut parts, incoming_body) = req.into_parts();
    parts.uri = target_uri;
    let body = match &token {
        Some(token) => {
            let body_state = BodyState::new(
                Arc::clone(&state.session),
                token.clone(),
                BodyPart::Request,
                state.body_limit,
                started,
            );
            into_proxy_body(capture_body_unsync(incoming_body, body_state))
        }
        None => into_proxy_body(incoming_body),
    };
    let request = Request::from_parts(parts, body);

    let response = match &state.client {
        OutboundClient::Direct(client) => client.request(request).await,
        OutboundClient::Upstream(client) => client.request(request).await,
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let message = format!("Upstream request failed: {error}");
            if let Some(token) = &token {
                let elapsed = elapsed_ms(started);
                state.session.commit_record(token, |record| {
                    record.timing.completed_ms = Some(elapsed);
                    record.state = RecordState::Error;
                    record.response = Some(ResponseData {
                        status_code: StatusCode::BAD_GATEWAY.as_u16(),
                        headers: Vec::new(),
                        body: None,
                    });
                    record.error = Some(RecordError {
                        message: message.clone(),
                        phase: Some(Phase::RequestSent),
                    });
                });
            }
            return status_response(StatusCode::BAD_GATEWAY);
        }
    };

    let (parts, incoming_body) = response.into_parts();
    if let Some(token) = &token {
        let elapsed = elapsed_ms(started);
        let status_code = parts.status.as_u16();
        let headers = record_headers(&parts.headers);
        state.session.commit_record(token, |record| {
            record.timing.response_headers_ms = Some(elapsed);
            record.response = Some(ResponseData {
                status_code,
                headers,
                body: None,
            });
        });
    }

    let body = match &token {
        Some(token) => {
            let body_state = BodyState::new(
                Arc::clone(&state.session),
                token.clone(),
                BodyPart::Response,
                state.body_limit,
                started,
            );
            into_proxy_body(capture_body_unsync(incoming_body, body_state))
        }
        None => into_proxy_body(incoming_body),
    };
    Response::from_parts(parts, body)
}

fn start_tunnel_record(
    state: &PassthroughState,
    req: &Request<Incoming>,
    client_addr: SocketAddr,
    authority: &str,
) -> Option<RecordToken> {
    let url = format!("https://{authority}");
    let record = Record {
        id: new_record_id(),
        started_at: timestamp_now(),
        http_version: http_version(req.version()),
        client_addr: client_addr.to_string(),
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
    state.session.start_record(record)
}

fn start_http_record(
    state: &PassthroughState,
    req: &Request<Incoming>,
    client_addr: SocketAddr,
    request_url: String,
) -> Option<RecordToken> {
    let record = Record {
        id: new_record_id(),
        started_at: timestamp_now(),
        http_version: http_version(req.version()),
        client_addr: client_addr.to_string(),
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
    state.session.start_record(record)
}

/// 根据客户端请求 URI 与 Host 头构造发往上游的绝对 URI。
fn outbound_uri(uri: &Uri, headers: &HeaderMap) -> Option<Uri> {
    if uri.scheme().is_some() && uri.authority().is_some() {
        return Some(uri.clone());
    }
    let host = headers.get(HOST)?.to_str().ok()?;
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    format!("http://{host}{path}").parse().ok()
}

fn into_proxy_body<B>(body: B) -> ProxyBody
where
    B: HttpBody<Data = Bytes> + Send + 'static,
    B::Error: StdError + Send + Sync + 'static,
{
    UnsyncBoxBody::new(body.map_err(|error| Box::new(error) as BoxError))
}

fn empty_body() -> ProxyBody {
    UnsyncBoxBody::new(
        Empty::<Bytes>::new().map_err(|never: Infallible| -> BoxError { match never {} }),
    )
}

fn status_response(status: StatusCode) -> Response<ProxyBody> {
    let mut response = Response::new(empty_body());
    *response.status_mut() = status;
    response
}

async fn connect_direct(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let host = strip_brackets(host);
    let stream = timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "direct connection timed out")
        })??;
    stream.set_nodelay(true)?;
    Ok(stream)
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// 到目标的直连或经上游代理建立的连接。
enum PassthroughTarget {
    Direct(TcpStream),
    Upstream(UpstreamStream),
}

impl AsyncRead for PassthroughTarget {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Upstream(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for PassthroughTarget {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Direct(stream) => Pin::new(stream).poll_write(context, buffer),
            Self::Upstream(stream) => Pin::new(stream).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(stream) => Pin::new(stream).poll_flush(context),
            Self::Upstream(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Upstream(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}
