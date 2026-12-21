use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http_body_util::BodyExt as _;
use http_body_util::Full;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::header::{HOST, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri, Version};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use url::Url;

use crate::proxy::body_capture::{BodyPart, BodyState, capture_body_unsync};
use crate::proxy::{
    ProxyError, absolute_url, build_https_connector, http_version, new_record_id, record_headers,
    timestamp_now,
};
use crate::record::{
    ConnectionType, Direction, HostRewrite, Phase, Record, RecordError, RecordState, RequestData,
    ResponseData, Timing,
};
use crate::session::{LiveSession, RuntimeMessages};

pub(super) type ReverseError = Box<dyn std::error::Error + Send + Sync>;
pub(super) type ReverseBody = UnsyncBoxBody<Bytes, ReverseError>;
pub(super) type ReverseClient = Client<HttpsConnector<HttpConnector>, ReverseBody>;

pub(super) struct ReverseConfig {
    session: Arc<LiveSession>,
    upstream: Url,
    preserve_host: bool,
    body_limit: u64,
    messages: RuntimeMessages,
}

/// 在已绑定的监听器上启动反向代理。
pub fn start_reverse_proxy(
    listener: TcpListener,
    session: Arc<LiveSession>,
    upstream: &str,
    preserve_host: bool,
    verify_tls: bool,
    body_limit: u64,
    messages: RuntimeMessages,
) -> Result<(), ProxyError> {
    let accept_messages = messages.clone();
    let (client, config) = prepare_reverse_runtime(
        session,
        upstream,
        preserve_host,
        verify_tls,
        body_limit,
        messages,
    )?;

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, client_addr)) => {
                    let client = client.clone();
                    let config = Arc::clone(&config);
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let client = client.clone();
                            let config = Arc::clone(&config);
                            async move {
                                let request = request.map(|body: Incoming| {
                                    body.map_err(|error| Box::new(error) as ReverseError)
                                        .boxed_unsync()
                                });
                                Ok::<_, Infallible>(
                                    handle_request(request, client, config, client_addr).await,
                                )
                            }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
                Err(error) => {
                    accept_messages.push(format!("Reverse proxy accept failed: {error}"));
                }
            }
        }
    });
    Ok(())
}

/// 校验上游 URL、构建 HTTPS 连接器与共享反向代理配置，供 HTTP/1.1 与 HTTP/3 入口复用。
pub(super) fn prepare_reverse_runtime(
    session: Arc<LiveSession>,
    upstream: &str,
    preserve_host: bool,
    verify_tls: bool,
    body_limit: u64,
    messages: RuntimeMessages,
) -> Result<(ReverseClient, Arc<ReverseConfig>), ProxyError> {
    let upstream = Url::parse(upstream).map_err(|error| ProxyError::Upstream(error.to_string()))?;
    if !matches!(upstream.scheme(), "http" | "https") || upstream.host_str().is_none() {
        return Err(ProxyError::Upstream(
            "upstream must be an http/https URL with a host".to_owned(),
        ));
    }

    let connector = build_https_connector(verify_tls)?;
    let client: ReverseClient = Client::builder(TokioExecutor::new()).build(connector);
    let config = Arc::new(ReverseConfig {
        session,
        upstream,
        preserve_host,
        body_limit,
        messages: messages.clone(),
    });
    Ok((client, config))
}

/// 处理单个反向代理请求：改写为上游目标 URI、按配置处理 Host 头并创建捕获记录，转发后捕获响应正文；上游失败时写入错误记录并返回 502。
pub(super) async fn handle_request(
    request: Request<ReverseBody>,
    client: ReverseClient,
    config: Arc<ReverseConfig>,
    client_addr: SocketAddr,
) -> Response<ReverseBody> {
    let started = Instant::now();
    let method = request.method().as_str().to_owned();
    let version = request.version();
    let original_uri = request.uri().clone();
    let original_headers = request.headers().clone();
    let client_url = absolute_url(
        &original_uri,
        &original_headers,
        if version == Version::HTTP_3 {
            "https"
        } else {
            "http"
        },
    );
    let original_client_host = original_headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| {
            original_uri
                .authority()
                .map(|authority| authority.to_string())
        });

    let (target_uri, upstream_host) = match upstream_target(&config.upstream, &original_uri) {
        Ok(target) => target,
        Err(error) => {
            config
                .messages
                .push(format!("Reverse proxy target error: {error}"));
            return bad_gateway();
        }
    };
    let target_url = target_uri.to_string();
    let host_rewrite = if config.preserve_host {
        None
    } else {
        original_client_host
            .as_ref()
            .filter(|client_host| !client_host.eq_ignore_ascii_case(&upstream_host))
            .map(|client_host| HostRewrite {
                client_host: client_host.clone(),
                upstream_host: upstream_host.clone(),
            })
    };

    let token = if config.session.recording() {
        let record = Record {
            id: new_record_id(),
            started_at: timestamp_now(),
            http_version: http_version(version),
            client_addr: client_addr.to_string(),
            direction: Direction::Reverse,
            connection_type: ConnectionType::Http,
            client_request_url: client_url,
            upstream_url: Some(target_url),
            host_rewrite,
            state: RecordState::Pending,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method,
                headers: record_headers(&original_headers),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        };
        config.session.start_record(record)
    } else {
        None
    };

    let (mut parts, incoming_body) = request.into_parts();
    if !config.preserve_host {
        parts.headers.remove(HOST);
        if let Ok(value) = HeaderValue::from_str(&upstream_host) {
            parts.headers.insert(HOST, value);
        }
    }
    parts.uri = target_uri;
    parts.version = Version::HTTP_11;

    let body: ReverseBody = match &token {
        Some(token) => {
            let state = BodyState::new(
                Arc::clone(&config.session),
                token.clone(),
                BodyPart::Request,
                config.body_limit,
                started,
            );
            capture_body_unsync(incoming_body, state)
        }
        None => incoming_body,
    };
    let request = Request::from_parts(parts, body);
    let response = match client.request(request).await {
        Ok(response) => response,
        Err(error) => {
            let message = format!("Upstream request failed: {error}");
            if let Some(token) = &token {
                let elapsed = elapsed_ms(started);
                config.session.commit_record(token, |record| {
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
            } else {
                config
                    .messages
                    .push(format!("Reverse proxy upstream error: {error}"));
            }
            return bad_gateway();
        }
    };

    let (parts, upstream_body) = response.into_parts();
    if let Some(token) = &token {
        let elapsed = elapsed_ms(started);
        let status_code = parts.status.as_u16();
        let headers = record_headers(&parts.headers);
        config.session.commit_record(token, |record| {
            record.timing.response_headers_ms = Some(elapsed);
            record.response = Some(ResponseData {
                status_code,
                headers,
                body: None,
            });
        });
    }

    let body: ReverseBody = match token {
        Some(token) => {
            let state = BodyState::new(
                Arc::clone(&config.session),
                token,
                BodyPart::Response,
                config.body_limit,
                started,
            );
            capture_body_unsync(upstream_body, state)
                .map_err(|error| Box::new(error) as ReverseError)
                .boxed_unsync()
        }
        None => upstream_body
            .map_err(|error| Box::new(error) as ReverseError)
            .boxed_unsync(),
    };
    Response::from_parts(parts, body)
}

/// 将上游 URL 的路径前缀与入站请求 URI 拼接为目标 URI，并返回含端口的目标 authority。
pub(crate) fn upstream_target(upstream: &Url, incoming: &Uri) -> Result<(Uri, String), String> {
    let host = upstream
        .host_str()
        .ok_or_else(|| "upstream has no host".to_owned())?;
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let authority = match upstream.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };

    let base_path = upstream.path().trim_end_matches('/');
    let incoming_path = incoming.path();
    let incoming_path = if incoming_path.is_empty() {
        "/"
    } else {
        incoming_path
    };
    let path = if base_path.is_empty() {
        incoming_path.to_owned()
    } else if incoming_path == "/" {
        format!("{base_path}/")
    } else {
        format!("{base_path}{incoming_path}")
    };
    let query = incoming
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let target = format!("{}://{authority}{path}{query}", upstream.scheme());
    let uri = target
        .parse::<Uri>()
        .map_err(|error| format!("failed to build upstream URI: {error}"))?;
    Ok((uri, authority))
}

fn bad_gateway() -> Response<ReverseBody> {
    let mut response = Response::new(empty_body());
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response
}

fn empty_body() -> ReverseBody {
    Full::new(Bytes::new())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
