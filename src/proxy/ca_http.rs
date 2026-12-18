use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{CONTENT_DISPOSITION, CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::session::RuntimeMessages;

struct CaHttpState {
    certificate: Vec<u8>,
    proxy_usage: String,
    socks_label: Option<String>,
}

/// 在已绑定的监听器上启动 CA 下载服务。
pub fn start_ca_http(
    listener: TcpListener,
    certificate_pem: Vec<u8>,
    proxy_usage: String,
    socks_label: Option<String>,
    messages: RuntimeMessages,
) {
    let state = Arc::new(CaHttpState {
        certificate: certificate_pem,
        proxy_usage,
        socks_label,
    });
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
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
        "/" => response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            page(&state.proxy_usage, state.socks_label.as_deref()),
        ),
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

/// 渲染 CA 下载引导页的 HTML，并嵌入代理使用说明。
fn page(proxy_usage: &str, socks_label: Option<&str>) -> String {
    let socks_usage = socks_label
        .map(|label| format!("<p>Set the client's SOCKS5 proxy to {label}.</p>"))
        .unwrap_or_default();
    format!(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>reqlog CA</title></head>
<body>
<h1>reqlog CA</h1>
<p>{proxy_usage}</p>
{socks_usage}
<ol>
  <li>Put this device on the same network as the machine running reqlog.</li>
  <li>Configure the app or system proxy as shown above when required.</li>
  <li>Download and install the <a href="/ca.crt">reqlog CA certificate</a>.</li>
  <li>Trust the certificate for HTTPS; downloading it does not trust it.</li>
  <li><strong>iPhone/iPad only:</strong> after installing the profile, open Settings → General → About → Certificate Trust Settings and enable full trust for reqlog CA. Android does not have this menu.</li>
  <li>Return to the reqlog terminal and press Enter to open the list; IP-mode recording starts automatically.</li>
</ol>
<p>Firefox and apps with their own trust store or certificate pinning may require separate configuration.</p>
<p><strong>Security:</strong> the IP-mode proxy and this CA download service are reachable over the network and have no authentication. Use them only on a trusted network.</p>
</body>
</html>
"#
    )
}
