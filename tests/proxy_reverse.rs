use std::sync::Arc;
use std::time::Duration;

use reqlog::cmd::init;
use reqlog::proxy::reverse::start_reverse_proxy;
use reqlog::record::{Direction, RecordState};
use reqlog::session::{LiveSession, RuntimeMessages};
use reqlog::storage::DataDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reverse_proxy_rewrites_host_and_captures_the_exchange() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::config::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let (host_sender, host_receiver) = oneshot::channel();
    tokio::spawn(async move {
        let mut host_sender = Some(host_sender);
        loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            let host_sender = host_sender.take();
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]);
                let host = request.lines().find_map(|line| {
                    line.strip_prefix("Host: ")
                        .or_else(|| line.strip_prefix("host: "))
                        .map(str::to_owned)
                });
                if let Some(sender) = host_sender {
                    let _ = sender.send(host);
                }
                let response =
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(response).await;
            });
        }
    });

    let session = Arc::new(LiveSession::new(
        100,
        u64::MAX,
        true,
        None,
        RuntimeMessages::new(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reverse_addr = listener.local_addr().unwrap();
    start_reverse_proxy(
        listener,
        Arc::clone(&session),
        &format!("http://{upstream_addr}"),
        false,
        true,
        1024,
        RuntimeMessages::new(),
    )
    .unwrap();

    let mut client = TcpStream::connect(reverse_addr).await.unwrap();
    client
        .write_all(b"GET /hello?x=1 HTTP/1.1\r\nHost: client.example\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("ok"));

    let upstream_host = tokio::time::timeout(Duration::from_secs(5), host_receiver)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(upstream_host, Some(upstream_addr.to_string()));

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
            "record was not captured"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let summary = session.summaries().into_iter().next().unwrap();
    assert_eq!(summary.method, "GET");
    assert!(summary.url.ends_with("/hello?x=1"));
    let record = session.record(&summary.id).unwrap();
    assert_eq!(record.direction, Direction::Reverse);
    let rewrite = record.host_rewrite.as_ref().unwrap();
    assert_eq!(rewrite.client_host, "client.example");
    assert_eq!(rewrite.upstream_host, upstream_addr.to_string());
    assert_eq!(
        record.upstream_url,
        Some(format!("http://{upstream_addr}/hello?x=1"))
    );
}
