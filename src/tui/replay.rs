use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::BodyExt as _;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{Empty, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, HOST, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use tokio::runtime::Handle;
use url::Url;

use crate::proxy::reverse::upstream_target;
use crate::proxy::upstream::{UpstreamConnector, UpstreamProxy};
use crate::proxy::{
    ProxyError, build_https_connector, build_upstream_https_connector, http_version, new_record_id,
    record_headers, timestamp_now,
};
use crate::record::{
    Body, ConnectionType, Direction, Header, HostRewrite, Phase, Record, RecordError, RecordState,
    RequestData, ResponseData, Timing,
};
use crate::session::{LiveSession, RecordToken, RuntimeMessages};

type ReplayBodyError = Box<dyn std::error::Error + Send + Sync>;
type ReplayBody = UnsyncBoxBody<Bytes, ReplayBodyError>;
type DirectClient = Client<HttpsConnector<HttpConnector>, ReplayBody>;
type UpstreamClient = Client<HttpsConnector<UpstreamConnector>, ReplayBody>;

/// 重放请求使用的出站路由，与当前运行中的代理配置保持一致。
#[derive(Debug, Clone)]
pub(crate) enum ReplayRoute {
    /// 正向代理路由；配置了上游代理时通过上游转发。
    Forward {
        /// 当前配置的 HTTP 或 SOCKS5 上游代理。
        upstream: Option<UpstreamProxy>,
    },
    /// 反向代理路由；按当前上游 URL 和 Host 策略重写请求。
    Reverse {
        /// 当前反向代理上游 URL。
        upstream: Url,
        /// 是否保留客户端原始 Host。
        preserve_host: bool,
    },
}

#[derive(Clone)]
enum ReplayClient {
    Direct(DirectClient),
    Upstream(UpstreamClient),
}

impl ReplayClient {
    async fn request(
        &self,
        request: Request<ReplayBody>,
    ) -> Result<Response<Incoming>, hyper_util::client::legacy::Error> {
        match self {
            Self::Direct(client) => client.request(request).await,
            Self::Upstream(client) => client.request(request).await,
        }
    }
}

/// 通过当前代理出站路由重放请求并在会话中生成新记录的服务。
#[derive(Clone)]
pub(crate) struct ReplayService {
    handle: Handle,
    session: Arc<LiveSession>,
    client: ReplayClient,
    route: ReplayRoute,
    body_limit: u64,
    messages: RuntimeMessages,
}

impl ReplayService {
    /// 创建重放服务，并按当前路由初始化直连或上游连接器。
    pub(crate) fn new(
        handle: Handle,
        session: Arc<LiveSession>,
        route: ReplayRoute,
        verify_tls: bool,
        body_limit: u64,
        messages: RuntimeMessages,
    ) -> Result<Self, ProxyError> {
        let client = match &route {
            ReplayRoute::Forward {
                upstream: Some(upstream),
            } => ReplayClient::Upstream(Client::builder(TokioExecutor::new()).build(
                build_upstream_https_connector(verify_tls, upstream.clone())?,
            )),
            ReplayRoute::Forward { upstream: None } | ReplayRoute::Reverse { .. } => {
                ReplayClient::Direct(
                    Client::builder(TokioExecutor::new()).build(build_https_connector(verify_tls)?),
                )
            }
        };
        Ok(Self {
            handle,
            session,
            client,
            route,
            body_limit,
            messages,
        })
    }

    /// 准备请求并异步重放；新记录先以待处理状态加入会话，完成后写入响应。
    pub(crate) fn replay(&self, source: &Record) -> Result<(), String> {
        let PreparedReplay {
            request,
            record,
            method,
            target,
            warnings,
            started,
        } = prepare_replay(source, &self.route)?;
        let token = self
            .session
            .start_record_forced(record)
            .ok_or_else(|| "failed to add the replay record to the session".to_owned())?;
        self.messages.push(format!("Replaying {method} {target}"));
        for warning in warnings {
            self.messages.push(warning);
        }
        let client = self.client.clone();
        let session = Arc::clone(&self.session);
        let messages = self.messages.clone();
        let body_limit = self.body_limit;
        let handle = self.handle.clone();
        handle.spawn(async move {
            execute_replay(
                client, session, token, request, started, body_limit, messages,
            )
            .await;
        });
        Ok(())
    }
}

struct PreparedReplay {
    request: Request<ReplayBody>,
    record: Record,
    method: String,
    target: String,
    warnings: Vec<String>,
    started: Instant,
}

struct RouteTarget {
    uri: Uri,
    client_request_url: String,
    host_rewrite: Option<HostRewrite>,
    direction: Direction,
    host: String,
}

fn prepare_replay(source: &Record, route: &ReplayRoute) -> Result<PreparedReplay, String> {
    if source.connection_type != ConnectionType::Http {
        return Err(format!(
            "only HTTP requests can be replayed (selected record is {})",
            source.connection_type
        ));
    }
    let started = Instant::now();
    let method = Method::from_bytes(source.request.method.as_bytes()).map_err(|error| {
        format!(
            "invalid request method `{}`: {error}",
            source.request.method
        )
    })?;

    let mut warnings = Vec::new();
    let body_bytes = prepare_body(source, &method, &mut warnings)?;
    let original_host = first_header_value(&source.request.headers, "host");
    let route_target = resolve_route(source, route, original_host)?;
    let headers = prepare_headers(source, &route_target.host, body_bytes.as_ref())?;

    let recorded_headers = record_headers(&headers);
    let recorded_body = body_bytes.as_ref().map(|bytes| body_from_bytes(bytes));
    let mut request = Request::new(replay_body(body_bytes));
    *request.method_mut() = method;
    *request.uri_mut() = route_target.uri.clone();
    *request.headers_mut() = headers;

    let target = route_target.uri.to_string();
    let record = build_pending_record(
        source,
        route_target,
        target.clone(),
        recorded_headers,
        recorded_body,
    );
    Ok(PreparedReplay {
        request,
        record,
        method: source.request.method.clone(),
        target,
        warnings,
        started,
    })
}

fn prepare_body(
    source: &Record,
    method: &Method,
    warnings: &mut Vec<String>,
) -> Result<Option<Bytes>, String> {
    let raw_body = match &source.request.body {
        Some(body) => {
            let bytes = body
                .decoded_bytes()
                .map_err(|error| format!("request body could not be decoded: {error}"))?;
            if body.truncated {
                warnings.push(format!(
                    "Replay uses the captured truncated request body ({} bytes captured)",
                    body.captured_bytes
                ));
            }
            if source.timing.request_sent_ms.is_none() {
                warnings.push(
                    "Replay request body may still have been in progress when captured".to_owned(),
                );
            }
            Some(bytes)
        }
        None => {
            if request_declares_body(&source.request.headers) {
                warnings.push(
                    "Replay request body is unavailable (not captured or dropped); sending without a body"
                        .to_owned(),
                );
            }
            None
        }
    };
    if *method == Method::HEAD && raw_body.as_ref().is_some_and(|bytes| !bytes.is_empty()) {
        warnings.push("Replay omitted the request body for HEAD".to_owned());
    }
    Ok(match raw_body {
        Some(bytes) if !bytes.is_empty() && *method != Method::HEAD => Some(Bytes::from(bytes)),
        _ => None,
    })
}

fn resolve_route(
    source: &Record,
    route: &ReplayRoute,
    original_host: Option<&str>,
) -> Result<RouteTarget, String> {
    match route {
        ReplayRoute::Forward { .. } => {
            let target_url = source
                .upstream_url
                .as_deref()
                .filter(|url| !url.is_empty())
                .unwrap_or(&source.client_request_url);
            let target_uri = parse_http_uri(target_url)?;
            let host = original_host
                .map(str::to_owned)
                .or_else(|| target_uri.authority().map(ToString::to_string))
                .ok_or_else(|| format!("replay URL has no host: {target_url}"))?;
            Ok(RouteTarget {
                uri: target_uri,
                client_request_url: target_url.to_owned(),
                host_rewrite: None,
                direction: Direction::Forward,
                host,
            })
        }
        ReplayRoute::Reverse {
            upstream,
            preserve_host,
        } => {
            let client_url = Url::parse(&source.client_request_url).map_err(|error| {
                format!(
                    "invalid client request URL `{}`: {error}",
                    source.client_request_url
                )
            })?;
            let mut path = client_url.path().to_owned();
            if path.is_empty() {
                path.push('/');
            }
            if let Some(query) = client_url.query() {
                path.push('?');
                path.push_str(query);
            }
            let incoming = path
                .parse::<Uri>()
                .map_err(|error| format!("invalid replay path `{path}`: {error}"))?;
            let (target_uri, upstream_host) = upstream_target(upstream, &incoming)?;
            let client_host = original_host
                .map(str::to_owned)
                .or_else(|| url_authority(&client_url));
            let (host_to_send, host_rewrite) = if *preserve_host {
                (client_host.unwrap_or_else(|| upstream_host.clone()), None)
            } else {
                let rewrite = client_host
                    .as_ref()
                    .filter(|host| !host.eq_ignore_ascii_case(&upstream_host))
                    .map(|client_host| HostRewrite {
                        client_host: client_host.clone(),
                        upstream_host: upstream_host.clone(),
                    });
                (upstream_host, rewrite)
            };
            Ok(RouteTarget {
                uri: target_uri,
                client_request_url: source.client_request_url.clone(),
                host_rewrite,
                direction: Direction::Reverse,
                host: host_to_send,
            })
        }
    }
}

fn prepare_headers(
    source: &Record,
    host_to_send: &str,
    body_bytes: Option<&Bytes>,
) -> Result<HeaderMap, String> {
    let connection_tokens = connection_header_tokens(&source.request.headers);
    let mut headers = HeaderMap::new();
    for header in &source.request.headers {
        if skip_replay_header(&header.name)
            || connection_tokens.contains(&header.name.to_ascii_lowercase())
        {
            continue;
        }
        let name = HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|error| format!("invalid request header name `{}`: {error}", header.name))?;
        let value = HeaderValue::from_str(&header.value).map_err(|error| {
            format!(
                "invalid request header value for `{}`: {error}",
                header.name
            )
        })?;
        headers.append(name, value);
    }
    let host_value = HeaderValue::from_str(host_to_send)
        .map_err(|error| format!("invalid Host header `{host_to_send}`: {error}"))?;
    headers.insert(HOST, host_value);
    if let Some(bytes) = body_bytes {
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&bytes.len().to_string()).expect("a body length is valid ASCII"),
        );
    } else if source.request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("content-length") && header.value.trim() == "0"
    }) {
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
    }
    Ok(headers)
}

fn build_pending_record(
    source: &Record,
    route: RouteTarget,
    target: String,
    headers: Vec<Header>,
    body: Option<Body>,
) -> Record {
    Record {
        id: new_record_id(),
        started_at: timestamp_now(),
        http_version: source.http_version.clone(),
        client_addr: "replay".to_owned(),
        direction: route.direction,
        connection_type: ConnectionType::Http,
        client_request_url: route.client_request_url,
        upstream_url: Some(target),
        host_rewrite: route.host_rewrite,
        state: RecordState::Pending,
        timing: Timing {
            request_sent_ms: None,
            response_headers_ms: None,
            completed_ms: None,
        },
        connection: None,
        request: RequestData {
            method: source.request.method.clone(),
            headers,
            body,
        },
        response: None,
        error: None,
        websocket: None,
    }
}

fn replay_body(bytes: Option<Bytes>) -> ReplayBody {
    match bytes {
        Some(bytes) => Full::new(bytes)
            .map_err(|never| -> ReplayBodyError { match never {} })
            .boxed_unsync(),
        None => Empty::new()
            .map_err(|never| -> ReplayBodyError { match never {} })
            .boxed_unsync(),
    }
}

async fn execute_replay(
    client: ReplayClient,
    session: Arc<LiveSession>,
    token: RecordToken,
    request: Request<ReplayBody>,
    started: Instant,
    body_limit: u64,
    messages: RuntimeMessages,
) {
    let response = match client.request(request).await {
        Ok(response) => response,
        Err(error) => {
            let elapsed = elapsed_ms(started);
            let message = format!("Replay request failed: {error}");
            let committed = session.commit_record(&token, |record| {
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
            if committed {
                messages.push(format!("Replay failed: {error}"));
            }
            return;
        }
    };

    let (parts, mut body) = response.into_parts();
    let headers_elapsed = elapsed_ms(started);
    let status = parts.status.as_u16();
    let headers = record_headers(&parts.headers);
    let version = http_version(parts.version);
    let committed = session.commit_record(&token, |record| {
        record.http_version = version;
        record.timing.request_sent_ms.get_or_insert(headers_elapsed);
        record.timing.response_headers_ms = Some(headers_elapsed);
        record.response = Some(ResponseData {
            status_code: status,
            headers,
            body: None,
        });
    });
    if !committed {
        return;
    }

    let mut captured = Vec::new();
    let mut total = 0_u64;
    let mut body_error = None;
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => {
                if let Some(data) = frame.data_ref() {
                    total = total.saturating_add(data.len() as u64);
                    if (captured.len() as u64) < body_limit {
                        let remaining = body_limit - captured.len() as u64;
                        let take =
                            usize::try_from(remaining.min(data.len() as u64)).unwrap_or(data.len());
                        captured.extend_from_slice(&data[..take]);
                    }
                }
            }
            Err(error) => {
                body_error = Some(format!("Replay response body failed: {error}"));
                break;
            }
        }
    }

    let elapsed = elapsed_ms(started);
    let response_body = body_with_total(&captured, total);
    if let Some(message) = body_error {
        let committed = session.commit_record(&token, |record| {
            if let Some(response) = &mut record.response {
                response.body = Some(response_body);
            }
            record.timing.completed_ms = Some(elapsed);
            record.state = RecordState::Error;
            record.error = Some(RecordError {
                message: message.clone(),
                phase: Some(Phase::ResponseComplete),
            });
        });
        if committed {
            messages.push(format!("Replay failed: {message}"));
        }
        return;
    }
    let committed = session.commit_record(&token, |record| {
        if let Some(response) = &mut record.response {
            response.body = Some(response_body);
        }
        record.timing.completed_ms = Some(elapsed);
        record.state = RecordState::Completed;
        record.error = None;
    });
    if committed {
        messages.push(format!("Replay completed: {status} in {elapsed}ms"));
    }
}

fn parse_http_uri(url: &str) -> Result<Uri, String> {
    let uri = url
        .parse::<Uri>()
        .map_err(|error| format!("invalid replay URL `{url}`: {error}"))?;
    let scheme = uri.scheme_str().unwrap_or_default();
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || uri.authority().is_none()
    {
        return Err(format!(
            "replay URL must be an absolute http(s) URL: `{url}`"
        ));
    }
    Ok(uri)
}

fn first_header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn connection_header_tokens(headers: &[Header]) -> HashSet<String> {
    headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("connection"))
        .flat_map(|header| header.value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

fn request_declares_body(headers: &[Header]) -> bool {
    headers.iter().any(|header| {
        (header.name.eq_ignore_ascii_case("content-length")
            && header
                .value
                .trim()
                .parse::<u64>()
                .is_ok_and(|length| length > 0))
            || (header.name.eq_ignore_ascii_case("transfer-encoding")
                && !header.value.trim().is_empty())
    })
}

fn skip_replay_header(name: &str) -> bool {
    name.starts_with(':')
        || name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("proxy-connection")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("te")
        || name.eq_ignore_ascii_case("trailer")
        || name.eq_ignore_ascii_case("upgrade")
        || name.eq_ignore_ascii_case("expect")
}

fn url_authority(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host),
    }
}

fn body_from_bytes(bytes: &[u8]) -> Body {
    body_with_total(bytes, bytes.len() as u64)
}

fn body_with_total(captured: &[u8], total: u64) -> Body {
    Body {
        data_base64: STANDARD.encode(captured),
        captured_bytes: captured.len() as u64,
        total_bytes: Some(total),
        truncated: total > captured.len() as u64,
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::record::{Direction, RequestData};

    fn header(name: &str, value: &str) -> Header {
        Header {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn body(bytes: &[u8]) -> Body {
        Body {
            data_base64: STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        }
    }

    fn source_record(method: &str, url: &str) -> Record {
        Record {
            id: "source".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: url.to_owned(),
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
                method: method.to_owned(),
                headers: Vec::new(),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        }
    }

    struct CapturedRequest {
        request_line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    async fn spawn_http_server(
        status: &'static str,
        response_body: &'static str,
    ) -> (SocketAddr, tokio::sync::oneshot::Receiver<CapturedRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 1024];
            let head_end = loop {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "client closed before sending request headers");
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                    break index;
                }
            };
            let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
            let mut lines = head.split("\r\n");
            let request_line = lines.next().unwrap_or_default().to_owned();
            let mut headers = Vec::new();
            let mut content_length = 0_usize;
            for line in lines {
                let Some((name, value)) = line.split_once(':') else {
                    continue;
                };
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim().to_owned();
                if name == "content-length" {
                    content_length = value.parse().unwrap_or(0);
                }
                headers.push((name, value));
            }
            let body_start = head_end + 4;
            while buffer.len() < body_start + content_length {
                let read = stream.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let body = buffer[body_start..buffer.len().min(body_start + content_length)].to_vec();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = sender.send(CapturedRequest {
                request_line,
                headers,
                body,
            });
        });
        (addr, receiver)
    }

    async fn spawn_connect_proxy() -> (SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut byte = [0_u8; 1];
            loop {
                client.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let first_line = head.lines().next().unwrap_or_default().to_owned();
            let authority = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let mut target = TcpStream::connect(&authority).await.unwrap();
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let _ = sender.send(first_line);
            let _ = tokio::io::copy_bidirectional(&mut client, &mut target).await;
        });
        (addr, receiver)
    }

    fn service(
        session: Arc<LiveSession>,
        route: ReplayRoute,
        body_limit: u64,
        messages: RuntimeMessages,
    ) -> ReplayService {
        ReplayService::new(
            Handle::current(),
            session,
            route,
            true,
            body_limit,
            messages,
        )
        .unwrap()
    }

    async fn wait_for_finished(session: &LiveSession) -> Arc<Record> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(summary) = session.summaries().first()
                && summary.state != RecordState::Pending
            {
                return session.record(&summary.id).unwrap();
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("replay did not finish: {:?}", session.summaries());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn forward_replay_sends_request_and_records_response() {
        let (addr, server) = spawn_http_server("201 Created", "replayed response").await;
        let messages = RuntimeMessages::new();
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            false,
            None,
            messages.clone(),
        ));
        let replay = service(
            Arc::clone(&session),
            ReplayRoute::Forward { upstream: None },
            1024,
            messages.clone(),
        );
        let target = format!("http://{addr}/echo?x=1");
        let mut source = source_record("POST", &target);
        source.request.headers = vec![
            header("Host", &addr.to_string()),
            header("Content-Type", "text/plain"),
            header("Connection", "keep-alive, X-Hop"),
            header("X-Hop", "drop"),
            header("X-Keep", "yes"),
            header("Content-Length", "7"),
        ];
        source.request.body = Some(body(b"payload"));

        replay.replay(&source).unwrap();

        assert_eq!(session.len(), 1);
        let record = wait_for_finished(&session).await;
        assert_eq!(record.state, RecordState::Completed);
        assert_ne!(record.id, source.id);
        assert_eq!(record.client_addr, "replay");
        assert_eq!(record.direction, Direction::Forward);
        assert_eq!(record.upstream_url.as_deref(), Some(target.as_str()));
        assert_eq!(record.request.method, "POST");
        assert_eq!(
            record
                .request
                .body
                .as_ref()
                .unwrap()
                .decoded_bytes()
                .unwrap(),
            b"payload"
        );
        assert!(
            record
                .request
                .headers
                .iter()
                .any(|header| { header.name == "x-keep" && header.value == "yes" })
        );
        assert!(
            !record
                .request
                .headers
                .iter()
                .any(|header| { header.name == "connection" || header.name == "x-hop" })
        );
        assert!(
            record
                .request
                .headers
                .iter()
                .any(|header| { header.name == "content-length" && header.value == "7" })
        );
        let response = record.response.as_ref().unwrap();
        assert_eq!(response.status_code, 201);
        assert_eq!(
            response.body.as_ref().unwrap().decoded_bytes().unwrap(),
            b"replayed response"
        );
        assert!(record.timing.response_headers_ms.is_some());
        assert!(record.timing.completed_ms.is_some());

        let captured = server.await.unwrap();
        assert_eq!(captured.request_line, "POST /echo?x=1 HTTP/1.1");
        assert_eq!(captured.body, b"payload");
        assert!(
            captured
                .headers
                .contains(&("host".to_owned(), addr.to_string()))
        );
        assert!(
            captured
                .headers
                .contains(&("x-keep".to_owned(), "yes".to_owned()))
        );
        assert!(
            !captured
                .headers
                .iter()
                .any(|(name, _)| { name == "connection" || name == "x-hop" })
        );
        let recent = messages.recent(4);
        assert!(
            recent
                .iter()
                .any(|message| message.starts_with("Replaying POST"))
        );
        assert!(
            recent
                .iter()
                .any(|message| message.starts_with("Replay completed: 201"))
        );
    }

    #[tokio::test]
    async fn forward_replay_uses_the_configured_upstream_proxy() {
        let (target_addr, server) = spawn_http_server("200 OK", "via upstream").await;
        let (proxy_addr, proxy_request) = spawn_connect_proxy().await;
        let messages = RuntimeMessages::new();
        let session = Arc::new(LiveSession::new(10, u64::MAX, true, None, messages.clone()));
        let replay = service(
            Arc::clone(&session),
            ReplayRoute::Forward {
                upstream: Some(UpstreamProxy::Http {
                    host: "127.0.0.1".to_owned(),
                    port: proxy_addr.port(),
                }),
            },
            1024,
            messages,
        );
        let target = format!("http://{target_addr}/through-upstream");
        let mut source = source_record("GET", &target);
        source.request.headers = vec![header("Host", &target_addr.to_string())];

        replay.replay(&source).unwrap();

        let record = wait_for_finished(&session).await;
        assert_eq!(record.state, RecordState::Completed);
        assert_eq!(
            record
                .response
                .as_ref()
                .unwrap()
                .body
                .as_ref()
                .unwrap()
                .decoded_bytes()
                .unwrap(),
            b"via upstream"
        );
        let proxy_line = proxy_request.await.unwrap();
        assert_eq!(proxy_line, format!("CONNECT {target_addr} HTTP/1.1"));
        let captured = server.await.unwrap();
        assert_eq!(captured.request_line, "GET /through-upstream HTTP/1.1");
    }

    #[tokio::test]
    async fn reverse_replay_maps_path_and_rewrites_host() {
        let (target_addr, server) = spawn_http_server("200 OK", "base path").await;
        let messages = RuntimeMessages::new();
        let session = Arc::new(LiveSession::new(10, u64::MAX, true, None, messages.clone()));
        let replay = service(
            Arc::clone(&session),
            ReplayRoute::Reverse {
                upstream: Url::parse(&format!("http://{target_addr}/base")).unwrap(),
                preserve_host: false,
            },
            1024,
            messages,
        );
        let mut source = source_record("GET", "http://client.example/echo?x=1");
        source.direction = Direction::Reverse;
        source.request.headers = vec![header("Host", "client.example")];

        replay.replay(&source).unwrap();

        let record = wait_for_finished(&session).await;
        assert_eq!(record.state, RecordState::Completed);
        assert_eq!(record.direction, Direction::Reverse);
        assert_eq!(record.client_request_url, "http://client.example/echo?x=1");
        assert_eq!(
            record.upstream_url.as_deref(),
            Some(format!("http://{target_addr}/base/echo?x=1").as_str())
        );
        let rewrite = record.host_rewrite.as_ref().unwrap();
        assert_eq!(rewrite.client_host, "client.example");
        assert_eq!(rewrite.upstream_host, target_addr.to_string());
        assert!(record.response.as_ref().is_some_and(|response| {
            response
                .body
                .as_ref()
                .is_some_and(|body| body.decoded_bytes().unwrap() == b"base path")
        }));

        let captured = server.await.unwrap();
        assert_eq!(captured.request_line, "GET /base/echo?x=1 HTTP/1.1");
        assert!(
            captured
                .headers
                .contains(&("host".to_owned(), target_addr.to_string()))
        );
    }

    #[test]
    fn reverse_replay_preserves_client_host_when_configured() {
        let route = ReplayRoute::Reverse {
            upstream: Url::parse("http://127.0.0.1:9000/base").unwrap(),
            preserve_host: true,
        };
        let mut source = source_record("GET", "http://client.example/echo");
        source.direction = Direction::Reverse;
        source.request.headers = vec![header("Host", "client.example")];

        let prepared = prepare_replay(&source, &route).unwrap();

        assert!(prepared.record.host_rewrite.is_none());
        assert!(
            prepared
                .record
                .request
                .headers
                .iter()
                .any(|header| header.name == "host" && header.value == "client.example")
        );
        assert_eq!(
            prepared.request.uri().to_string(),
            "http://127.0.0.1:9000/base/echo"
        );
    }

    #[test]
    fn replay_rejects_non_http_records_and_invalid_requests() {
        let route = ReplayRoute::Forward { upstream: None };

        let mut websocket = source_record("GET", "http://example.com/socket");
        websocket.connection_type = ConnectionType::WebSocket;
        let error = prepare_replay(&websocket, &route).err().unwrap();
        assert!(error.contains("only HTTP requests"));

        let mut tunnel = source_record("CONNECT", "https://example.com");
        tunnel.connection_type = ConnectionType::Tunnel;
        let error = prepare_replay(&tunnel, &route).err().unwrap();
        assert!(error.contains("only HTTP requests"));

        let mut invalid_body = source_record("POST", "http://example.com/");
        invalid_body.request.body = Some(Body {
            data_base64: "not-base64".to_owned(),
            captured_bytes: 3,
            total_bytes: Some(3),
            truncated: false,
        });
        let error = prepare_replay(&invalid_body, &route).err().unwrap();
        assert!(error.contains("request body could not be decoded"));

        let invalid_url = source_record("GET", "ftp://example.com/");
        let error = prepare_replay(&invalid_url, &route).err().unwrap();
        assert!(error.contains("absolute http(s) URL"));
    }

    #[test]
    fn replay_warns_for_truncated_and_head_bodies() {
        let route = ReplayRoute::Forward { upstream: None };
        let mut truncated = source_record("POST", "http://example.com/");
        truncated.request.body = Some(Body {
            data_base64: STANDARD.encode(b"partial"),
            captured_bytes: 7,
            total_bytes: Some(20),
            truncated: true,
        });
        truncated.timing.request_sent_ms = None;
        let prepared = prepare_replay(&truncated, &route).unwrap();
        assert!(
            prepared
                .warnings
                .iter()
                .any(|warning| warning.contains("truncated request body"))
        );
        assert!(
            prepared
                .warnings
                .iter()
                .any(|warning| warning.contains("still have been in progress"))
        );

        let mut head = source_record("HEAD", "http://example.com/");
        head.request.body = Some(body(b"ignored"));
        let prepared = prepare_replay(&head, &route).unwrap();
        assert!(prepared.record.request.body.is_none());
        assert!(
            prepared
                .warnings
                .iter()
                .any(|warning| warning.contains("omitted the request body for HEAD"))
        );

        let mut missing_body = source_record("POST", "http://example.com/");
        missing_body.request.headers = vec![header("Content-Length", "10")];
        let prepared = prepare_replay(&missing_body, &route).unwrap();
        assert!(prepared.record.request.body.is_none());
        assert!(
            prepared
                .warnings
                .iter()
                .any(|warning| warning.contains("body is unavailable"))
        );
    }

    #[test]
    fn replay_truncates_captured_response_body_at_limit() {
        let captured = b"0123456789";
        let body = body_with_total(captured, 10);
        assert_eq!(body.captured_bytes, 10);
        assert!(!body.truncated);

        let truncated = body_with_total(&captured[..4], 10);
        assert_eq!(truncated.captured_bytes, 4);
        assert_eq!(truncated.total_bytes, Some(10));
        assert!(truncated.truncated);
    }

    #[tokio::test]
    async fn replay_connection_failure_records_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });
        let messages = RuntimeMessages::new();
        let session = Arc::new(LiveSession::new(10, u64::MAX, true, None, messages.clone()));
        let replay = service(
            Arc::clone(&session),
            ReplayRoute::Forward { upstream: None },
            1024,
            messages.clone(),
        );
        let mut source = source_record("GET", &format!("http://{addr}/fail"));
        source.request.headers = vec![header("Host", &addr.to_string())];

        replay.replay(&source).unwrap();

        let record = wait_for_finished(&session).await;
        assert_eq!(record.state, RecordState::Error);
        let response = record.response.as_ref().unwrap();
        assert_eq!(response.status_code, 502);
        let error = record.error.as_ref().unwrap();
        assert!(error.message.contains("Replay request failed"));
        assert_eq!(error.phase, Some(Phase::RequestSent));
        assert!(
            messages
                .recent(4)
                .iter()
                .any(|message| message.starts_with("Replay failed:"))
        );
    }
}
