use std::fs;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqlog::cmd::init;
use reqlog::proxy::forward::{ForwardConfig, start_forward_proxy};
use reqlog::record::RecordState;
use reqlog::session::{LiveSession, RuntimeMessages};
use reqlog::storage::DataDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_http_proxy_captures_a_request_and_response() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::config::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let response = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\npong!";
                let _ = stream.write_all(response).await;
            });
        }
    });

    let messages = RuntimeMessages::new();
    let session = Arc::new(LiveSession::new(
        100,
        u64::MAX,
        true,
        None,
        messages.clone(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let certificate_pem = fs::read_to_string(data_dir.ca_certificate()).unwrap();
    let private_key_pem = fs::read_to_string(data_dir.ca_private_key()).unwrap();
    start_forward_proxy(
        listener,
        ForwardConfig {
            session: Arc::clone(&session),
            body_limit: 1024,
            ca_certificate_pem: certificate_pem,
            ca_private_key_pem: private_key_pem,
            verify_tls: true,
            messages,
            activity: reqlog::proxy::ProxyActivity::default(),
            upstream: None,
        },
    )
    .unwrap();

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let request = format!(
        "POST http://{upstream_addr}/post HTTP/1.1\r\nHost: {upstream_addr}\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nping"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("pong!"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if session.summaries().iter().any(|summary| {
            summary.method == "POST"
                && summary.status == Some(200)
                && summary.state == RecordState::Completed
                && summary.response_size == Some(5)
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "record was not captured; messages: {:?}",
            session.summaries()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let summary = session
        .summaries()
        .into_iter()
        .find(|summary| summary.method == "POST")
        .unwrap();
    assert_eq!(summary.host, "127.0.0.1");
    assert!(summary.url.ends_with("/post"));
    let record = session.record(&summary.id).unwrap();
    let request_body = STANDARD
        .decode(record.request.body.as_ref().unwrap().data_base64.as_bytes())
        .unwrap();
    let response_body = STANDARD
        .decode(
            record
                .response
                .as_ref()
                .unwrap()
                .body
                .as_ref()
                .unwrap()
                .data_base64
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(request_body, b"ping");
    assert_eq!(response_body, b"pong!");
}
