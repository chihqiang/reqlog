use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use futures_util::{SinkExt, StreamExt};
use hudsucker::tokio_tungstenite::tungstenite::Error as WsError;
use hudsucker::tokio_tungstenite::tungstenite::Message;
use hudsucker::tokio_tungstenite::tungstenite::handshake::server::Request as HandshakeRequest;
use hudsucker::tokio_tungstenite::{Connector, accept_hdr_async, client_async_tls_with_config};
use hyper::Request;
use hyper::Uri;
use hyper::header::{HOST, HeaderName, HeaderValue};
use tokio::net::{TcpListener, TcpStream};

use crate::proxy::upstream::UpstreamProxy;
use crate::session::RuntimeMessages;

pub(super) const UPSTREAM_SCHEME_HEADER: &str = "x-reqlog-upstream-scheme";
pub(super) const UPSTREAM_AUTHORITY_HEADER: &str = "x-reqlog-upstream-authority";

/// 启动本机 WebSocket 上游桥接监听器。
///
/// Hudsucker 负责浏览器侧的握手与抓包，本桥接器负责通过上游代理连接真实目标。
pub(super) fn start_websocket_bridge(
    listener: std::net::TcpListener,
    upstream: Arc<UpstreamProxy>,
    tls_connector: Connector,
    messages: RuntimeMessages,
) {
    tokio::spawn(async move {
        let listener = match TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(error) => {
                messages.push(format!("WebSocket bridge listener failed: {error}"));
                return;
            }
        };
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let upstream = Arc::clone(&upstream);
                    let tls_connector = tls_connector.clone();
                    let messages = messages.clone();
                    tokio::spawn(async move {
                        if let Err(error) = bridge_connection(stream, upstream, tls_connector).await
                        {
                            messages.push(format!("WebSocket upstream bridge failed: {error}"));
                        }
                    });
                }
                Err(error) => {
                    messages.push(format!("WebSocket bridge listener stopped: {error}"));
                    break;
                }
            }
        }
    });
}

async fn bridge_connection(
    stream: TcpStream,
    upstream: Arc<UpstreamProxy>,
    tls_connector: Connector,
) -> Result<()> {
    let captured = Arc::new(Mutex::new(None));
    let callback_captured = Arc::clone(&captured);
    let server = accept_hdr_async(stream, move |request: &HandshakeRequest, response| {
        *callback_captured.lock().unwrap() = Some(request.clone());
        Ok(response)
    })
    .await
    .context("accepting the local WebSocket handshake")?;
    let request = captured
        .lock()
        .unwrap()
        .take()
        .context("WebSocket handshake request was not captured")?;

    let scheme_header = HeaderName::from_static(UPSTREAM_SCHEME_HEADER);
    let authority_header = HeaderName::from_static(UPSTREAM_AUTHORITY_HEADER);
    let scheme = request
        .headers()
        .get(&scheme_header)
        .and_then(|value| value.to_str().ok())
        .context("missing upstream WebSocket scheme")?
        .to_owned();
    let authority = request
        .headers()
        .get(&authority_header)
        .and_then(|value| value.to_str().ok())
        .context("missing upstream WebSocket authority")?
        .to_owned();
    if !matches!(scheme.as_str(), "ws" | "wss") {
        anyhow::bail!("unsupported upstream WebSocket scheme");
    }

    let path = request
        .uri()
        .path_and_query()
        .map(|path| path.as_str())
        .unwrap_or("/");
    let target_uri: Uri = format!("{scheme}://{authority}{path}")
        .parse()
        .context("invalid upstream WebSocket target URI")?;
    let target_host = target_uri
        .host()
        .context("upstream WebSocket target host is missing")?
        .to_owned();
    let target_port = target_uri
        .port_u16()
        .unwrap_or(if scheme == "wss" { 443 } else { 80 });

    let mut headers = request.headers().clone();
    headers.remove(&scheme_header);
    headers.remove(&authority_header);
    headers.insert(
        HOST,
        HeaderValue::from_str(&authority).context("invalid upstream WebSocket authority")?,
    );
    let mut outbound = Request::builder()
        .method(request.method().clone())
        .uri(target_uri)
        .version(hyper::Version::HTTP_11)
        .body(())
        .context("building upstream WebSocket request")?;
    *outbound.headers_mut() = headers;

    let stream = upstream
        .connect(&target_host, target_port)
        .await
        .context("connecting to the upstream WebSocket target")?;
    let (upstream, _) = client_async_tls_with_config(outbound, stream, None, Some(tls_connector))
        .await
        .context("performing the upstream WebSocket handshake")?;

    forward_websocket(server, upstream).await
}

async fn forward_websocket<C, U>(client: C, upstream: U) -> Result<()>
where
    C: futures_util::Stream<Item = Result<Message, WsError>>
        + futures_util::Sink<Message, Error = WsError>
        + Unpin
        + Send
        + 'static,
    U: futures_util::Stream<Item = Result<Message, WsError>>
        + futures_util::Sink<Message, Error = WsError>
        + Unpin
        + Send
        + 'static,
{
    let (mut client_sink, mut client_stream) = client.split();
    let (mut upstream_sink, mut upstream_stream) = upstream.split();
    let client_to_upstream = async {
        while let Some(message) = client_stream.next().await {
            let message = message?;
            upstream_sink.send(message).await?;
        }
        Ok::<(), WsError>(())
    };
    let upstream_to_client = async {
        while let Some(message) = upstream_stream.next().await {
            let message = message?;
            client_sink.send(message).await?;
        }
        Ok::<(), WsError>(())
    };
    tokio::select! {
        result = client_to_upstream => result.context("forwarding WebSocket messages to upstream")?,
        result = upstream_to_client => result.context("forwarding upstream WebSocket messages")?,
    }
    Ok(())
}
