use std::net::SocketAddr;
use std::sync::Arc;

use bytes::{Buf, Bytes};
use futures_util::stream;
use h3::server::RequestStream;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::Response;
use hyper::body::Frame;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, Issuer, KeyPair, KeyUsagePurpose};

use super::reverse::{
    ReverseBody, ReverseClient, ReverseConfig, ReverseError, handle_request,
    prepare_reverse_runtime,
};
use crate::proxy::ProxyError;
use crate::session::{LiveSession, RuntimeMessages};

/// 启动 HTTP/3 反向代理所需的配置。
pub struct ReverseHttp3Config {
    /// 接收捕获记录的实时会话。
    pub session: Arc<LiveSession>,
    /// 请求转发到的上游 URL。
    pub upstream: String,
    /// 转发时保留客户端的 Host 头。
    pub preserve_host: bool,
    /// 校验上游 TLS 证书。
    pub verify_tls: bool,
    /// 每个请求或响应最多捕获的正文字节数。
    pub body_limit: u64,
    /// PEM 编码的本地 CA 证书。
    pub ca_certificate_pem: String,
    /// PEM 编码的本地 CA 私钥。
    pub ca_private_key_pem: String,
    /// 运行时诊断信息的输出目标。
    pub messages: RuntimeMessages,
}

/// 在 UDP 监听器上启动 HTTP/3（QUIC）反向代理。
pub fn start_reverse_http3(
    listen: SocketAddr,
    config: ReverseHttp3Config,
) -> Result<SocketAddr, ProxyError> {
    let accept_messages = config.messages.clone();
    let server_config = build_server_config(
        &config.ca_certificate_pem,
        &config.ca_private_key_pem,
        listen,
    )?;
    let endpoint =
        quinn::Endpoint::server(server_config, listen).map_err(|source| ProxyError::Bind {
            address: listen,
            source,
        })?;
    let bound = endpoint.local_addr().map_err(|source| ProxyError::Bind {
        address: listen,
        source,
    })?;
    let (client, reverse_config) = prepare_reverse_runtime(
        config.session,
        &config.upstream,
        config.preserve_host,
        config.verify_tls,
        config.body_limit,
        config.messages,
    )?;

    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let client = client.clone();
            let reverse_config = Arc::clone(&reverse_config);
            let messages = accept_messages.clone();
            tokio::spawn(async move {
                let connection = match incoming.await {
                    Ok(connection) => connection,
                    Err(error) => {
                        messages.push(format!("HTTP/3 connection failed: {error}"));
                        return;
                    }
                };
                if let Err(error) =
                    serve_connection(connection, client, reverse_config, messages.clone()).await
                {
                    messages.push(format!("HTTP/3 connection error: {error}"));
                }
            });
        }
    });
    Ok(bound)
}

/// 使用本地 CA 为本次服务签发服务器证书，并构建启用 h3 ALPN 的 quinn 服务器配置。
fn build_server_config(
    ca_certificate_pem: &str,
    ca_private_key_pem: &str,
    listen: SocketAddr,
) -> Result<quinn::ServerConfig, ProxyError> {
    let ca_key =
        KeyPair::from_pem(ca_private_key_pem).map_err(|error| ProxyError::Ca(error.to_string()))?;
    let issuer = Issuer::from_ca_cert_pem(ca_certificate_pem, ca_key)
        .map_err(|error| ProxyError::Ca(error.to_string()))?;
    let key = KeyPair::generate().map_err(|error| ProxyError::Tls(error.to_string()))?;
    let mut params = CertificateParams::new(server_names(listen))
        .map_err(|error| ProxyError::Tls(error.to_string()))?;
    params
        .distinguished_name
        .push(DnType::CommonName, "reqlog HTTP/3");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let certificate = params
        .signed_by(&key, &issuer)
        .map_err(|error| ProxyError::Tls(error.to_string()))?;
    let key_der = PrivatePkcs8KeyDer::from(key.serialize_der());

    let provider = Arc::new(quinn::rustls::crypto::aws_lc_rs::default_provider());
    let mut tls_config = quinn::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| ProxyError::Tls(error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivateKeyDer::Pkcs8(key_der),
        )
        .map_err(|error| ProxyError::Tls(error.to_string()))?;
    tls_config.alpn_protocols = vec![b"h3".to_vec()];
    let quic_config = QuicServerConfig::try_from(tls_config)
        .map_err(|error| ProxyError::Tls(error.to_string()))?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(quic_config)))
}

/// 收集证书需要覆盖的服务器名称：回环地址、绑定 IP 与各非回环网卡地址，并去重排序。
fn server_names(bind: SocketAddr) -> Vec<String> {
    let mut names = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if !bind.ip().is_unspecified() {
        names.push(bind.ip().to_string());
    }
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            let ip = interface.ip();
            if !ip.is_unspecified() && !ip.is_loopback() {
                names.push(ip.to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// 在单个 QUIC 连接上循环接收 HTTP/3 请求流，为每个请求启动反向代理处理并回写响应。
async fn serve_connection(
    connection: quinn::Connection,
    client: ReverseClient,
    config: Arc<ReverseConfig>,
    messages: RuntimeMessages,
) -> Result<(), String> {
    let peer = connection.remote_address();
    let mut connection: h3::server::Connection<h3_quinn::Connection, Bytes> =
        h3::server::Connection::new(h3_quinn::Connection::new(connection))
            .await
            .map_err(|error| error.to_string())?;
    loop {
        match connection
            .accept()
            .await
            .map_err(|error| error.to_string())?
        {
            Some(resolver) => {
                let client = client.clone();
                let config = Arc::clone(&config);
                let messages = messages.clone();
                tokio::spawn(async move {
                    let (request, stream) = match resolver.resolve_request().await {
                        Ok(request) => request,
                        Err(error) => {
                            messages.push(format!("HTTP/3 request failed: {error}"));
                            return;
                        }
                    };
                    let (send, recv) = stream.split();
                    let request = request.map(|()| request_body(recv));
                    let response = handle_request(request, client, config, peer).await;
                    if let Err(error) = send_response(send, response).await {
                        messages.push(format!("HTTP/3 response failed: {error}"));
                    }
                });
            }
            None => return Ok(()),
        }
    }
}

/// 将 HTTP/3 接收流适配为反向代理正文类型，按帧转发数据并把流错误转为正文错误。
fn request_body(recv: RequestStream<h3_quinn::RecvStream, Bytes>) -> ReverseBody {
    let frames = stream::unfold(recv, |mut recv| async move {
        match recv.recv_data().await {
            Ok(Some(mut chunk)) => {
                let length = chunk.remaining();
                let bytes = chunk.copy_to_bytes(length);
                Some((Ok(Frame::data(bytes)), recv))
            }
            Ok(None) => None,
            Err(error) => Some((Err(Box::new(error) as ReverseError), recv)),
        }
    });
    StreamBody::new(frames).boxed_unsync()
}

/// 移除逐跳响应头后，将响应状态、正文数据与 trailers 写入 HTTP/3 发送流并结束流。
async fn send_response(
    mut stream: RequestStream<h3_quinn::SendStream<Bytes>, Bytes>,
    response: Response<ReverseBody>,
) -> Result<(), String> {
    let (mut parts, mut body) = response.into_parts();
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "transfer-encoding",
        "upgrade",
        "te",
    ] {
        parts.headers.remove(name);
    }
    stream
        .send_response(Response::from_parts(parts, ()))
        .await
        .map_err(|error| error.to_string())?;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| error.to_string())?;
        match frame.into_data() {
            Ok(data) => stream
                .send_data(data)
                .await
                .map_err(|error| error.to_string())?,
            Err(frame) => {
                if let Ok(trailers) = frame.into_trailers() {
                    stream
                        .send_trailers(trailers)
                        .await
                        .map_err(|error| error.to_string())?;
                }
            }
        }
    }
    stream.finish().await.map_err(|error| error.to_string())?;
    Ok(())
}
