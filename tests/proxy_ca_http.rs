use std::time::Duration;

use reqlog::proxy::ca_http::start_ca_http;
use reqlog::session::RuntimeMessages;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

async fn get(addr: std::net::SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(response).unwrap()
}

#[tokio::test]
async fn ca_download_service_serves_the_certificate_and_page() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let certificate = b"-----BEGIN CERTIFICATE-----\nexample\n-----END CERTIFICATE-----\n";
    start_ca_http(
        listener,
        certificate.to_vec(),
        "Set the client's HTTP proxy to 127.0.0.1:28602.".to_owned(),
        Some("127.0.0.1:28603".to_owned()),
        RuntimeMessages::new(),
    );

    let page = get(addr, "/").await;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("reqlog CA"));
    assert!(page.contains("127.0.0.1:28602"));
    assert!(page.contains("Set the client's SOCKS5 proxy to 127.0.0.1:28603."));
    assert!(page.contains("no authentication"));

    let certificate_response = get(addr, "/ca.crt").await;
    assert!(certificate_response.starts_with("HTTP/1.1 200"));
    assert!(certificate_response.contains("BEGIN CERTIFICATE"));
    assert!(!certificate_response.contains("PRIVATE KEY"));

    let missing = get(addr, "/missing").await;
    assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
}
