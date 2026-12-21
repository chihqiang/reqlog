use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{CONTENT_DISPOSITION, CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::config::ProxyDirection;
use crate::proxy::activity::ProxyActivity;
use crate::session::RuntimeMessages;

/// 启动 CA 下载服务所需的配置。
pub struct CaHttpConfig {
    /// CA 证书 PEM 内容。
    pub certificate_pem: Vec<u8>,
    /// CA 证书 SHA-256 指纹（十六进制）。
    pub fingerprint_sha256: String,
    /// 当前代理方向。
    pub direction: ProxyDirection,
    /// HTTP 代理端口。
    pub http_port: u16,
    /// SOCKS5 代理端口；未监听时为 `None`。
    pub socks_port: Option<u16>,
    /// 客户端连通性统计。
    pub activity: ProxyActivity,
    /// 运行时诊断信息。
    pub messages: RuntimeMessages,
}

struct CaHttpState {
    certificate: Vec<u8>,
    fingerprint_sha256: String,
    direction: ProxyDirection,
    http_port: u16,
    socks_port: Option<u16>,
}

/// 在已绑定的监听器上启动 CA 下载服务。
pub fn start_ca_http(listener: TcpListener, config: CaHttpConfig) {
    let CaHttpConfig {
        certificate_pem,
        fingerprint_sha256,
        direction,
        http_port,
        socks_port,
        activity,
        messages,
    } = config;
    let state = Arc::new(CaHttpState {
        certificate: certificate_pem,
        fingerprint_sha256,
        direction,
        http_port,
        socks_port,
    });
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    activity.record_ca_request(peer);
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let state = Arc::clone(&state);
                            async move { Ok::<_, Infallible>(handle(request, &state)) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
                Err(error) => {
                    messages.push(format!("CA download server accept failed: {error}"));
                }
            }
        }
    });
}

/// 根据请求路径返回 CA 下载首页、证书文件或 404 响应。
fn handle(request: Request<hyper::body::Incoming>, state: &CaHttpState) -> Response<Full<Bytes>> {
    match request.uri().path() {
        "/" => response(StatusCode::OK, "text/html; charset=utf-8", page(state)),
        "/ca.crt" | "/reqlog-ca.crt" => certificate_response(&state.certificate),
        _ => response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            "Not found\n".to_owned(),
        ),
    }
}

fn certificate_response(certificate: &[u8]) -> Response<Full<Bytes>> {
    let body = Full::new(Bytes::copy_from_slice(certificate));
    let mut response = Response::new(body);
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-x509-ca-cert"),
    );
    response.headers_mut().insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"reqlog-ca.crt\""),
    );
    response
}

fn response(status: StatusCode, content_type: &'static str, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

/// 渲染 CA 下载引导页的 HTML，包含代理端口、证书指纹和分平台配置步骤。
fn page(state: &CaHttpState) -> String {
    let proxy_usage = match state.direction {
        ProxyDirection::Forward => format!(
            "Set the client's HTTP proxy to the IP address shown in the reqlog guide, port {}.",
            state.http_port
        ),
        ProxyDirection::Reverse => {
            "Reverse mode: open the address shown in the reqlog guide directly; no proxy setting is needed.".to_owned()
        }
    };
    let socks_usage = state
        .socks_port
        .map(|port| {
            format!(
                "<p>Optional SOCKS5 proxy: same IP address, port {port}. iOS Wi-Fi settings only accept an HTTP proxy and cannot configure SOCKS5; use an app-level SOCKS5 setting if the app supports it.</p>"
            )
        })
        .unwrap_or_default();
    format!(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>reqlog CA</title></head>
<body>
<h1>reqlog CA</h1>
<p>{proxy_usage}</p>
{socks_usage}
<h2>Certificate fingerprint (SHA-256)</h2>
<p><code>{fingerprint}</code></p>
<p>Compare this fingerprint with the one shown in the reqlog terminal before trusting the CA. This page is served over plain HTTP, so do not trust it without matching the fingerprint.</p>
<h2>Configure the proxy</h2>
<ul>
  <li><strong>iPhone / iPad:</strong> Settings &gt; Wi-Fi &gt; (i) &gt; Configure Proxy &gt; Manual, then enter the server and port shown in the reqlog guide. iOS Wi-Fi settings only accept an HTTP proxy; SOCKS5 cannot be configured there.</li>
  <li><strong>Android:</strong> Wi-Fi &gt; long-press the network &gt; Modify network &gt; Advanced options &gt; Proxy &gt; Manual. Configure SOCKS5 inside the app.</li>
  <li><strong>Desktop / terminal:</strong> use the HTTP proxy address shown in reqlog, or copy the Proxy environment command with <code>e</code> on the guide page.</li>
</ul>
<h2>Install and trust the CA</h2>
<ol>
  <li>Put this device on the same network as the machine running reqlog.</li>
  <li>Download the <a href="/ca.crt">reqlog CA certificate</a>.</li>
  <li><strong>iPhone / iPad:</strong> install the profile in Settings &gt; General &gt; VPN &amp; Device Management, then open Settings &gt; General &gt; About &gt; Certificate Trust Settings and enable full trust for reqlog CA.</li>
  <li><strong>Android:</strong> Settings &gt; Security &gt; Encryption &amp; credentials &gt; Install a certificate &gt; CA certificate. Android 7+ apps often trust only system CAs, so user-installed CAs may not be accepted.</li>
  <li>Firefox and apps with their own trust store or certificate pinning may require separate configuration.</li>
</ol>
<h2>After you trust the CA</h2>
<ol>
  <li>Configure the proxy and install the CA, then return to the reqlog terminal and press Enter to open the request list.</li>
  <li>IP-mode recording starts automatically; the guide page's connectivity check shows requests received from clients.</li>
</ol>
<p><strong>Security:</strong> the IP-mode proxy and this CA download service are reachable over the network and have no authentication. Use them only on a trusted network.</p>
</body>
</html>
"#,
        fingerprint = state.fingerprint_sha256
    )
}
