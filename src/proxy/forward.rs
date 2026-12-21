use std::net::SocketAddr;
use std::sync::Arc;

use hudsucker::tokio_tungstenite::Connector;
use hudsucker::{
    Proxy,
    certificate_authority::RcgenAuthority,
    rcgen::{Issuer, KeyPair},
    rustls::crypto::aws_lc_rs,
};
use hyper_util::client::legacy::connect::Connect;
use tokio::net::TcpListener;

use crate::proxy::activity::ProxyActivity;
use crate::proxy::capture::{CaptureContext, CaptureHandler, CaptureWebSocketHandler};
use crate::proxy::upstream::UpstreamProxy;
use crate::proxy::websocket_bridge::start_websocket_bridge;
use crate::proxy::{
    ProxyError, build_https_connector, build_upstream_https_connector, build_websocket_connector,
};
use crate::session::{LiveSession, RuntimeMessages};

/// 启动正向代理所需的配置。
pub struct ForwardConfig {
    /// 接收捕获记录的实时会话。
    pub session: Arc<LiveSession>,
    /// 每个请求或响应最多捕获的正文字节数。
    pub body_limit: u64,
    /// PEM 编码的本地 CA 证书。
    pub ca_certificate_pem: String,
    /// PEM 编码的本地 CA 私钥。
    pub ca_private_key_pem: String,
    /// 是否校验上游 TLS 证书。
    pub verify_tls: bool,
    /// 运行时诊断信息的输出目标。
    pub messages: RuntimeMessages,
    /// 手动指定的 HTTP 或 SOCKS5 上游代理。
    pub upstream: Option<UpstreamProxy>,
    /// 客户端连通性统计。
    pub activity: ProxyActivity,
}

/// 在已绑定的监听器上启动正向代理。
pub fn start_forward_proxy(listener: TcpListener, config: ForwardConfig) -> Result<(), ProxyError> {
    let ForwardConfig {
        session,
        body_limit,
        ca_certificate_pem,
        ca_private_key_pem,
        verify_tls,
        messages,
        upstream,
        activity,
    } = config;

    let key_pair = KeyPair::from_pem(&ca_private_key_pem)
        .map_err(|error| ProxyError::Ca(error.to_string()))?;
    let issuer = Issuer::from_ca_cert_pem(&ca_certificate_pem, key_pair)
        .map_err(|error| ProxyError::Ca(error.to_string()))?;
    let authority = RcgenAuthority::new(issuer, 1_024, aws_lc_rs::default_provider());
    let websocket_connector = build_websocket_connector(verify_tls)?;

    let websocket_bridge = if let Some(upstream) = &upstream {
        let bind_address = SocketAddr::from(([127, 0, 0, 1], 0));
        let listener =
            std::net::TcpListener::bind(bind_address).map_err(|source| ProxyError::Bind {
                address: bind_address,
                source,
            })?;
        listener
            .set_nonblocking(true)
            .map_err(|source| ProxyError::Bind {
                address: bind_address,
                source,
            })?;
        let address = listener.local_addr().map_err(|source| ProxyError::Bind {
            address: bind_address,
            source,
        })?;
        start_websocket_bridge(
            listener,
            Arc::new(upstream.clone()),
            websocket_connector.clone(),
            messages.clone(),
        );
        Some(address)
    } else {
        None
    };

    let context = Arc::new(CaptureContext::new(
        session,
        body_limit,
        websocket_bridge,
        activity,
    ));

    if let Some(upstream) = upstream {
        let connector = build_upstream_https_connector(verify_tls, upstream)?;
        spawn_proxy(
            listener,
            connector,
            websocket_connector,
            authority,
            context,
            messages,
        )
    } else {
        let connector = build_https_connector(verify_tls)?;
        spawn_proxy(
            listener,
            connector,
            websocket_connector,
            authority,
            context,
            messages,
        )
    }
}

fn spawn_proxy<C>(
    listener: TcpListener,
    connector: C,
    websocket_connector: Connector,
    authority: RcgenAuthority,
    context: Arc<CaptureContext>,
    messages: RuntimeMessages,
) -> Result<(), ProxyError>
where
    C: Connect + Clone + Send + Sync + 'static,
{
    let websocket_handler = CaptureWebSocketHandler::new(Arc::clone(&context));
    let handler = CaptureHandler::new(context);

    let proxy = Proxy::builder()
        .with_listener(listener)
        .with_ca(authority)
        .with_http_connector(connector)
        .with_http_handler(handler)
        .with_websocket_handler(websocket_handler)
        .with_websocket_connector(websocket_connector)
        .build()
        .map_err(|error| ProxyError::Start(error.to_string()))?;

    tokio::spawn(async move {
        if let Err(error) = proxy.start().await {
            messages.push(format!("Forward proxy stopped: {error}"));
        }
    });
    Ok(())
}
