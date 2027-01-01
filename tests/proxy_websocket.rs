use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use fast_socks5::client::{Config as Socks5Config, Socks5Stream};
use futures_util::{SinkExt, StreamExt};
use hudsucker::rustls;
use hudsucker::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use hudsucker::tokio_tungstenite::tungstenite::Message;
use hudsucker::tokio_tungstenite::{accept_async, client_async};
use reqlog::cmd::init;
use reqlog::proxy::forward::{ForwardConfig, start_forward_proxy};
use reqlog::proxy::socks::{SocksProxyConfig, start_socks_proxy};
use reqlog::proxy::upstream::UpstreamProxy;
use reqlog::record::{
    ConnectionType, Record, RecordState, WebSocketDirection, WebSocketMessageKind,
};
use reqlog::session::{LiveSession, RuntimeMessages};
use reqlog::storage::DataDir;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn tls_acceptor() -> TlsAcceptor {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate = certified.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

fn tls_connector(ca_path: &std::path::Path) -> TlsConnector {
    let pem = pem::parse(fs::read(ca_path).unwrap()).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(pem.into_contents()))
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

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

async fn connect_tunnel(proxy_addr: SocketAddr, authority: &str) -> TcpStream {
    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let head = read_connect_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    stream
}

async fn spawn_http_connect_proxy() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                break;
            };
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
    address
}

async fn echo_websocket<S>(stream: S)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(mut websocket) = accept_async(stream).await else {
        return;
    };
    while let Some(item) = websocket.next().await {
        let Ok(message) = item else {
            break;
        };
        if message.is_close() {
            let _ = websocket.close(None).await;
            break;
        }
        if websocket.send(message).await.is_err() {
            break;
        }
    }
}

async fn spawn_tls_echo_server(acceptor: TlsAcceptor) -> u16 {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = upstream.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = upstream.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    echo_websocket(stream).await;
                }
            });
        }
    });
    port
}

async fn start_forward_capture(
    data_dir: &DataDir,
    verify_tls: bool,
) -> (Arc<LiveSession>, SocketAddr) {
    start_forward_capture_with_upstream(data_dir, verify_tls, None).await
}

async fn start_forward_capture_with_upstream(
    data_dir: &DataDir,
    verify_tls: bool,
    upstream: Option<UpstreamProxy>,
) -> (Arc<LiveSession>, SocketAddr) {
    let session = session();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    start_forward_proxy(
        listener,
        ForwardConfig {
            session: Arc::clone(&session),
            body_limit: 1024,
            ca_certificate_pem: fs::read_to_string(data_dir.ca_certificate()).unwrap(),
            ca_private_key_pem: fs::read_to_string(data_dir.ca_private_key()).unwrap(),
            verify_tls,
            messages: RuntimeMessages::new(),
            activity: reqlog::proxy::ProxyActivity::default(),
            upstream,
        },
    )
    .unwrap();
    (session, proxy_addr)
}

async fn wait_for_websocket_record(session: &LiveSession) -> Arc<Record> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(summary) = session
            .summaries()
            .into_iter()
            .find(|summary| summary.connection_type == ConnectionType::WebSocket)
            && let Some(record) = session.record(&summary.id)
            && record
                .websocket
                .as_ref()
                .is_some_and(|websocket| websocket.messages.len() >= 4)
        {
            return record;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "WebSocket record was not captured; records: {:?}",
            session.summaries()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_websocket_capture(record: &Record) {
    assert_eq!(record.connection_type, ConnectionType::WebSocket);
    assert_eq!(record.state, RecordState::Completed);
    assert_eq!(
        record
            .response
            .as_ref()
            .map(|response| response.status_code),
        Some(101)
    );
    assert!(record.request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("upgrade")
            && header.value.eq_ignore_ascii_case("websocket")
    }));

    let websocket = record.websocket.as_ref().unwrap();
    assert!(websocket.messages.iter().any(|message| {
        message.direction == WebSocketDirection::ClientToServer
            && message.kind == WebSocketMessageKind::Text
            && message.payload.decoded_bytes().unwrap() == b"hello"
    }));
    assert!(websocket.messages.iter().any(|message| {
        message.direction == WebSocketDirection::ServerToClient
            && message.kind == WebSocketMessageKind::Text
            && message.payload.decoded_bytes().unwrap() == b"hello"
    }));
    assert!(websocket.messages.iter().any(|message| {
        message.direction == WebSocketDirection::ClientToServer
            && message.kind == WebSocketMessageKind::Binary
            && message.payload.decoded_bytes().unwrap() == [0, 1, 2]
    }));
    assert!(websocket.messages.iter().any(|message| {
        message.direction == WebSocketDirection::ServerToClient
            && message.kind == WebSocketMessageKind::Binary
            && message.payload.decoded_bytes().unwrap() == [0, 1, 2]
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_proxy_captures_handshake_and_bidirectional_messages() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::defs::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = upstream.accept().await else {
                break;
            };
            tokio::spawn(echo_websocket(stream));
        }
    });

    let (session, proxy_addr) = start_forward_capture(&data_dir, true).await;
    let stream = connect_tunnel(proxy_addr, &upstream_addr.to_string()).await;
    let url = format!("ws://{upstream_addr}/chat");
    let (mut websocket, response) = client_async(url, stream).await.unwrap();
    assert_eq!(response.status(), 101);

    websocket.send(Message::text("hello")).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.to_text().unwrap(), "hello");

    let binary = vec![0_u8, 1, 2];
    websocket.send(Message::binary(binary)).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.into_data(), vec![0_u8, 1, 2]);

    let record = wait_for_websocket_record(&session).await;
    assert_websocket_capture(&record);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wss_proxy_captures_handshake_and_bidirectional_messages() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::defs::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let acceptor = tls_acceptor();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = upstream.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    echo_websocket(stream).await;
                }
            });
        }
    });

    let (session, proxy_addr) = start_forward_capture(&data_dir, false).await;
    let stream = connect_tunnel(proxy_addr, &format!("localhost:{upstream_port}")).await;
    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let stream = connector.connect(server_name, stream).await.unwrap();
    let (mut websocket, response) =
        client_async(format!("wss://localhost:{upstream_port}/chat"), stream)
            .await
            .unwrap();
    assert_eq!(response.status(), 101);

    websocket.send(Message::text("hello")).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.to_text().unwrap(), "hello");

    websocket
        .send(Message::binary(vec![0_u8, 1, 2]))
        .await
        .unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.into_data(), vec![0_u8, 1, 2]);

    let record = wait_for_websocket_record(&session).await;
    assert_websocket_capture(&record);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socks_proxy_captures_wss_handshake_and_bidirectional_messages() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::defs::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let acceptor = tls_acceptor();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = upstream.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    echo_websocket(stream).await;
                }
            });
        }
    });

    let (session, http_proxy) = start_forward_capture(&data_dir, false).await;
    let wildcard_http_proxy = format!("0.0.0.0:{}", http_proxy.port()).parse().unwrap();
    let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_addr = socks_listener.local_addr().unwrap();
    start_socks_proxy(SocksProxyConfig {
        listener: socks_listener,
        http_proxy: wildcard_http_proxy,
        intercept_ports: vec![upstream_port],
        bridge_all: false,
        messages: RuntimeMessages::new(),
        activity: reqlog::proxy::ProxyActivity::default(),
    });

    let socks = Socks5Stream::connect(
        socks_addr,
        "localhost".to_owned(),
        upstream_port,
        Socks5Config::default(),
    )
    .await
    .unwrap();
    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let stream = connector.connect(server_name, socks).await.unwrap();
    let (mut websocket, response) =
        client_async(format!("wss://localhost:{upstream_port}/chat"), stream)
            .await
            .unwrap();
    assert_eq!(response.status(), 101);

    websocket.send(Message::text("hello")).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.to_text().unwrap(), "hello");

    websocket
        .send(Message::binary(vec![0_u8, 1, 2]))
        .await
        .unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.into_data(), vec![0_u8, 1, 2]);

    let record = wait_for_websocket_record(&session).await;
    assert_websocket_capture(&record);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_capture_uses_http_upstream_proxy() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::defs::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream_port = spawn_tls_echo_server(tls_acceptor()).await;
    let upstream_proxy = spawn_http_connect_proxy().await;
    let upstream = UpstreamProxy::parse(&format!("http://{upstream_proxy}")).unwrap();
    let (session, proxy_addr) =
        start_forward_capture_with_upstream(&data_dir, false, Some(upstream)).await;

    let stream = connect_tunnel(proxy_addr, &format!("localhost:{upstream_port}")).await;
    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let stream = connector.connect(server_name, stream).await.unwrap();
    let (mut websocket, response) =
        client_async(format!("wss://localhost:{upstream_port}/chat"), stream)
            .await
            .unwrap();
    assert_eq!(response.status(), 101);

    websocket.send(Message::text("hello")).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.to_text().unwrap(), "hello");
    websocket
        .send(Message::binary(vec![0_u8, 1, 2]))
        .await
        .unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.into_data(), vec![0_u8, 1, 2]);

    let record = wait_for_websocket_record(&session).await;
    assert_websocket_capture(&record);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_capture_uses_socks5_upstream_proxy() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::defs::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream_port = spawn_tls_echo_server(tls_acceptor()).await;
    let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_addr = socks_listener.local_addr().unwrap();
    start_socks_proxy(SocksProxyConfig {
        listener: socks_listener,
        http_proxy: "127.0.0.1:1".parse().unwrap(),
        intercept_ports: Vec::new(),
        bridge_all: false,
        messages: RuntimeMessages::new(),
        activity: reqlog::proxy::ProxyActivity::default(),
    });
    let upstream = UpstreamProxy::parse(&format!("socks5://{socks_addr}")).unwrap();
    let (session, proxy_addr) =
        start_forward_capture_with_upstream(&data_dir, false, Some(upstream)).await;

    let stream = connect_tunnel(proxy_addr, &format!("localhost:{upstream_port}")).await;
    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let stream = connector.connect(server_name, stream).await.unwrap();
    let (mut websocket, response) =
        client_async(format!("wss://localhost:{upstream_port}/chat"), stream)
            .await
            .unwrap();
    assert_eq!(response.status(), 101);

    websocket.send(Message::text("hello")).await.unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.to_text().unwrap(), "hello");
    websocket
        .send(Message::binary(vec![0_u8, 1, 2]))
        .await
        .unwrap();
    let echo = websocket.next().await.unwrap().unwrap();
    assert_eq!(echo.into_data(), vec![0_u8, 1, 2]);

    let record = wait_for_websocket_record(&session).await;
    assert_websocket_capture(&record);
}
