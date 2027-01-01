use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use reqlog::proxy::passthrough::{PassthroughConfig, start_passthrough_proxy};
use reqlog::proxy::upstream::UpstreamProxy;
use reqlog::record::{ConnectionType, RecordState};
use reqlog::session::{LiveSession, RuntimeMessages};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

fn session() -> Arc<LiveSession> {
    Arc::new(LiveSession::new(
        100,
        u64::MAX,
        true,
        None,
        RuntimeMessages::new(),
    ))
}

async fn read_connect_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

async fn wait_for_record<F>(session: &LiveSession, predicate: F)
where
    F: Fn(&reqlog::record::RecordSummary) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if session.summaries().iter().any(&predicate) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "record was not captured; messages: {:?}",
            session.summaries()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn spawn_echo_target() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 1024];
                while let Ok(read) = stream.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    if stream.write_all(&buffer[..read]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

async fn spawn_http_connect_proxy() -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0_u8; 1];
                    if client.read_exact(&mut byte).await.is_err() {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head);
                let Some(authority) = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                else {
                    return;
                };
                let Ok(mut target) = TcpStream::connect(authority).await else {
                    let _ = client
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                };
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut target).await;
            });
        }
    });
    (address, connections)
}

async fn start_passthrough(
    upstream: Option<UpstreamProxy>,
    session: Arc<LiveSession>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    start_passthrough_proxy(
        listener,
        PassthroughConfig {
            session,
            body_limit: 1024,
            verify_tls: true,
            upstream,
            messages: RuntimeMessages::new(),
            activity: reqlog::proxy::ProxyActivity::default(),
        },
    )
    .unwrap();
    address
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passthrough_connect_tunnels_through_http_upstream_and_records_tunnel() {
    let target_port = spawn_echo_target().await;
    let (upstream_proxy, connections) = spawn_http_connect_proxy().await;
    let upstream = UpstreamProxy::parse(&format!("http://{upstream_proxy}")).unwrap();
    let session = session();
    let proxy_addr = start_passthrough(Some(upstream), Arc::clone(&session)).await;

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(
            format!(
                "CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let head = read_connect_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    stream.write_all(b"ping").await.unwrap();
    let mut payload = [0_u8; 4];
    stream.read_exact(&mut payload).await.unwrap();
    assert_eq!(&payload, b"ping");

    assert_eq!(connections.load(Ordering::SeqCst), 1);
    let url = format!("https://127.0.0.1:{target_port}");
    wait_for_record(&session, |summary| {
        summary.method == "CONNECT"
            && summary.connection_type == ConnectionType::Tunnel
            && summary.state == RecordState::Completed
            && summary.status == Some(200)
            && summary.url == url
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passthrough_connect_tunnels_directly_without_upstream() {
    let target_port = spawn_echo_target().await;
    let session = session();
    let proxy_addr = start_passthrough(None, Arc::clone(&session)).await;

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(
            format!(
                "CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let head = read_connect_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    stream.write_all(b"pong").await.unwrap();
    let mut payload = [0_u8; 4];
    stream.read_exact(&mut payload).await.unwrap();
    assert_eq!(&payload, b"pong");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passthrough_forwards_plain_http_and_captures_bodies() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = upstream.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let response = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\npong!";
                let _ = stream.write_all(response).await;
            });
        }
    });

    let session = session();
    let proxy_addr = start_passthrough(None, Arc::clone(&session)).await;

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

    wait_for_record(&session, |summary| {
        summary.method == "POST"
            && summary.status == Some(200)
            && summary.state == RecordState::Completed
            && summary.connection_type == ConnectionType::Http
            && summary.url == format!("http://{upstream_addr}/post")
    })
    .await;
    let record = session
        .summaries()
        .into_iter()
        .find(|summary| summary.method == "POST")
        .map(|summary| session.record(&summary.id).unwrap())
        .unwrap();
    assert_eq!(record.request.body.as_ref().unwrap().total_bytes, Some(4));
    assert_eq!(
        record
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .total_bytes,
        Some(5)
    );
}
