use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf as _, Bytes};
use reqlog::cmd::init;
use reqlog::proxy::reverse_http3::{ReverseHttp3Config, start_reverse_http3};
use reqlog::record::{Direction, RecordState};
use reqlog::session::{LiveSession, RuntimeMessages};
use reqlog::storage::DataDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reverse_http3_proxy_captures_a_request_and_response() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::config::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();
    let ca_pem = fs::read_to_string(data_dir.ca_certificate()).unwrap();
    let ca_key_pem = fs::read_to_string(data_dir.ca_private_key()).unwrap();

    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let (request_sender, mut request_receiver) = mpsc::channel(1);
    tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let mut buffer = Vec::new();
        let header_end = loop {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
                break position + 4;
            }
        };
        let content_length = String::from_utf8_lossy(&buffer[..header_end])
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buffer.len() < header_end + content_length {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            buffer.extend_from_slice(&chunk[..read]);
        }
        request_sender.send(buffer).await.unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
            )
            .await
            .unwrap();
    });

    let session = Arc::new(LiveSession::new(
        100,
        u64::MAX,
        true,
        None,
        RuntimeMessages::new(),
    ));
    let messages = RuntimeMessages::new();
    let http3_addr = start_reverse_http3(
        "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        ReverseHttp3Config {
            session: Arc::clone(&session),
            upstream: format!("http://{upstream_addr}"),
            preserve_host: false,
            verify_tls: true,
            body_limit: 1024,
            ca_certificate_pem: ca_pem.clone(),
            ca_private_key_pem: ca_key_pem,
            messages: messages.clone(),
        },
    )
    .unwrap();

    let (response, response_body) = send_http3_request(http3_addr, &ca_pem).await;
    assert_eq!(response, 200);
    assert_eq!(response_body, b"{\"ok\":true}");

    let upstream_request = tokio::time::timeout(Duration::from_secs(5), request_receiver.recv())
        .await
        .unwrap()
        .unwrap();
    let upstream_request = String::from_utf8_lossy(&upstream_request);
    assert!(upstream_request.starts_with("POST /hello?x=1 HTTP/1.1\r\n"));
    assert!(upstream_request.contains("hello over h3"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if session
            .summaries()
            .iter()
            .any(|summary| summary.state == RecordState::Completed && summary.status == Some(200))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "HTTP/3 record was not captured"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let summary = session.summaries().into_iter().next().unwrap();
    assert_eq!(summary.method, "POST");
    let record = session.record(&summary.id).unwrap();
    assert_eq!(record.http_version, "HTTP/3");
    assert_eq!(record.direction, Direction::Reverse);
    assert!(record.client_request_url.starts_with("https://localhost:"));
    assert!(record.client_request_url.ends_with("/hello?x=1"));
    assert!(
        record
            .request
            .headers
            .iter()
            .any(|header| header.name == "x-test" && header.value == "h3")
    );
    assert_eq!(
        record
            .request
            .body
            .as_ref()
            .unwrap()
            .decoded_bytes()
            .unwrap(),
        b"hello over h3"
    );
    assert_eq!(record.response.as_ref().unwrap().status_code, 200);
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
        b"{\"ok\":true}"
    );
}

async fn send_http3_request(address: SocketAddr, ca_pem: &str) -> (u16, Vec<u8>) {
    let mut roots = quinn::rustls::RootCertStore::empty();
    let ca_der = pem::parse(ca_pem.as_bytes()).unwrap().into_contents();
    roots
        .add(quinn::rustls::pki_types::CertificateDer::from(ca_der))
        .unwrap();
    let provider = Arc::new(quinn::rustls::crypto::aws_lc_rs::default_provider());
    let mut tls = quinn::rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let client_config = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap(),
    ));
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config);
    let connection = endpoint
        .connect(address, "localhost")
        .unwrap()
        .await
        .unwrap();
    let (mut h3_connection, mut send_request) =
        h3::client::new(h3_quinn::Connection::new(connection))
            .await
            .unwrap();
    let request = hyper::Request::builder()
        .method("POST")
        .uri(format!("https://localhost:{}/hello?x=1", address.port()))
        .header("x-test", "h3")
        .body(())
        .unwrap();
    let mut stream = send_request.send_request(request).await.unwrap();
    stream
        .send_data(Bytes::from_static(b"hello over h3"))
        .await
        .unwrap();
    stream.finish().await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        let length = chunk.remaining();
        body.extend_from_slice(&chunk.copy_to_bytes(length));
    }
    let _ = h3_connection.shutdown(0).await;
    endpoint.wait_idle().await;
    (status, body)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
