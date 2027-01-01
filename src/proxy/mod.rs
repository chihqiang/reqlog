mod activity;
mod body_capture;
/// 用于下载 reqlog CA 证书的精简 HTTP 服务器。
pub mod ca_http;
mod capture;
/// 使用 hudsucker 启动正向代理。
pub mod forward;
/// IP 模式接入引导与 CA 下载服务的地址选择。
pub mod net;
/// 不解密 HTTPS、不依赖 CA 的直通正向代理。
pub mod passthrough;
/// 反向代理模式：将请求转发到已配置的上游。
pub mod reverse;
/// HTTP/3（QUIC）反向代理入口。
pub mod reverse_http3;
/// 将 SOCKS5 CONNECT 桥接到本机 HTTP 代理的终端 SOCKS 监听器。
pub mod socks;
/// 手动 HTTP/HTTPS/SOCKS 系统代理的设置与恢复。
pub mod system_proxy;
/// 手动指定的 HTTP 或 SOCKS5 上游代理。
pub mod upstream;
/// 将 WebSocket 请求转交给上游代理的本机桥接器。
mod websocket_bridge;

pub use activity::{ProxyActivity, ProxyActivitySnapshot};

use std::net::SocketAddr;
use std::sync::Arc;

use hyper::HeaderMap;
use hyper::Uri;
use hyper::Version;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::HttpConnector;
use thiserror::Error;

use crate::proxy::upstream::{UpstreamConnector, UpstreamProxy};
use crate::record::Header;

/// 准备代理运行时期间返回的错误。
#[derive(Debug, Error)]
pub enum ProxyError {
    /// 配置的监听地址无效。
    #[error("Invalid proxy listen address: {0}")]
    Address(String),
    /// 无法绑定代理监听器。
    #[error("Failed to bind {address}: {source}")]
    Bind {
        /// 无法绑定的地址。
        address: SocketAddr,
        /// 底层网络错误。
        #[source]
        source: std::io::Error,
    },
    /// 无法加载用于 HTTPS 拦截的本地 CA。
    #[error("Failed to load the CA for HTTPS interception: {0}")]
    Ca(String),
    /// 无法构建出站 TLS 配置。
    #[error("Failed to configure outbound TLS: {0}")]
    Tls(String),
    /// 代理服务器启动失败。
    #[error("Failed to start the proxy: {0}")]
    Start(String),
    /// 反向代理的上游 URL 无效。
    #[error("Invalid reverse-proxy upstream URL: {0}")]
    Upstream(String),
    /// 上游代理地址无效。
    #[error("Invalid upstream proxy: {0}")]
    UpstreamProxy(String),
}

/// 返回一个新的记录标识符。
pub fn new_record_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 以 RFC 3339 字符串返回当前 UTC 时间。
pub fn timestamp_now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// 将 hyper 的 HTTP 头转换为有序的记录头。
pub fn record_headers(headers: &HeaderMap) -> Vec<Header> {
    headers
        .iter()
        .map(|(name, value)| Header {
            name: name.as_str().to_owned(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect()
}

/// 返回人类可读的 HTTP 版本。
pub fn http_version(version: Version) -> String {
    match version {
        Version::HTTP_09 => "HTTP/0.9".to_owned(),
        Version::HTTP_10 => "HTTP/1.0".to_owned(),
        Version::HTTP_11 => "HTTP/1.1".to_owned(),
        Version::HTTP_2 => "HTTP/2".to_owned(),
        Version::HTTP_3 => "HTTP/3".to_owned(),
        _ => format!("{version:?}"),
    }
}

/// 根据请求 URI 和可选的 Host 头重建绝对 URL。
pub fn absolute_url(uri: &Uri, headers: &HeaderMap, default_scheme: &str) -> String {
    if uri.scheme().is_some() && uri.authority().is_some() {
        return uri.to_string();
    }
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    match headers
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok())
    {
        Some(host) if !host.is_empty() => format!("{default_scheme}://{host}{path}"),
        _ => path.to_owned(),
    }
}

/// 构建用于上游请求的 HTTP/HTTPS 连接器。
pub fn build_https_connector(
    verify_tls: bool,
) -> Result<HttpsConnector<HttpConnector>, ProxyError> {
    let config = build_tls_client_config(verify_tls)?;
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.enforce_http(false);
    Ok(HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(connector))
}

/// 构建通过指定上游代理转发请求的 HTTP/HTTPS 连接器。
pub(crate) fn build_upstream_https_connector(
    verify_tls: bool,
    upstream: UpstreamProxy,
) -> Result<HttpsConnector<UpstreamConnector>, ProxyError> {
    let config = build_tls_client_config(verify_tls)?;
    Ok(HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(UpstreamConnector::new(upstream)))
}

/// 构建用于 WSS 上游连接的 WebSocket 连接器。
pub fn build_websocket_connector(
    verify_tls: bool,
) -> Result<hudsucker::tokio_tungstenite::Connector, ProxyError> {
    Ok(hudsucker::tokio_tungstenite::Connector::Rustls(Arc::new(
        build_tls_client_config(verify_tls)?,
    )))
}

fn build_tls_client_config(
    verify_tls: bool,
) -> Result<hudsucker::rustls::ClientConfig, ProxyError> {
    use hyper_rustls::ConfigBuilderExt as _;

    let provider = hudsucker::rustls::crypto::aws_lc_rs::default_provider();
    let config = if verify_tls {
        hudsucker::rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|error| ProxyError::Tls(error.to_string()))?
            .with_webpki_roots()
            .with_no_client_auth()
    } else {
        let provider = Arc::new(provider);
        hudsucker::rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .map_err(|error| ProxyError::Tls(error.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification { provider }))
            .with_no_client_auth()
    };
    Ok(config)
}

#[derive(Debug)]
struct NoCertificateVerification {
    provider: Arc<hudsucker::rustls::crypto::CryptoProvider>,
}

impl hudsucker::rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    /// 始终接受上游服务器证书，仅在关闭 TLS 校验时使用。
    fn verify_server_cert(
        &self,
        _end_entity: &hudsucker::rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[hudsucker::rustls::pki_types::CertificateDer<'_>],
        _server_name: &hudsucker::rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: hudsucker::rustls::pki_types::UnixTime,
    ) -> Result<hudsucker::rustls::client::danger::ServerCertVerified, hudsucker::rustls::Error>
    {
        Ok(hudsucker::rustls::client::danger::ServerCertVerified::assertion())
    }

    /// 使用 rustls 提供的 TLS 1.2 签名校验实现验证握手签名。
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &hudsucker::rustls::pki_types::CertificateDer<'_>,
        dss: &hudsucker::rustls::DigitallySignedStruct,
    ) -> Result<hudsucker::rustls::client::danger::HandshakeSignatureValid, hudsucker::rustls::Error>
    {
        hudsucker::rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    /// 使用 rustls 提供的 TLS 1.3 签名校验实现验证握手签名。
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &hudsucker::rustls::pki_types::CertificateDer<'_>,
        dss: &hudsucker::rustls::DigitallySignedStruct,
    ) -> Result<hudsucker::rustls::client::danger::HandshakeSignatureValid, hudsucker::rustls::Error>
    {
        hudsucker::rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    /// 返回当前 provider 支持的签名算法列表。
    fn supported_verify_schemes(&self) -> Vec<hudsucker::rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
