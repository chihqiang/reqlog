use std::fs;
use std::sync::Arc;
use std::time::Duration;

use hudsucker::rustls;
use hudsucker::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use reqlog::cmd::init;
use reqlog::proxy::forward::{ForwardConfig, start_forward_proxy};
use reqlog::proxy::upstream::UpstreamProxy;
use reqlog::record::{ConnectionType, RecordState};
use reqlog::session::{LiveSession, RuntimeMessages};
use reqlog::storage::DataDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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

async fn spawn_https_target() -> u16 {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = upstream.local_addr().unwrap().port();
    let acceptor = tls_acceptor();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = upstream.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = tls.read(&mut buffer).await;
                let response =
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure";
                let _ = tls.write_all(response).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

async fn spawn_http_connect_proxy() -> std::net::SocketAddr {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn https_mitm_captures_an_inner_request() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::config::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream_port = spawn_https_target().await;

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
            verify_tls: false,
            messages: RuntimeMessages::new(),
            activity: reqlog::proxy::ProxyActivity::default(),
            upstream: None,
        },
    )
    .unwrap();

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(
            format!(
                "CONNECT localhost:{upstream_port} HTTP/1.1\r\nHost: localhost:{upstream_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let head = read_connect_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(server_name, stream).await.unwrap();
    let request = format!(
        "GET /secure HTTP/1.1\r\nHost: localhost:{upstream_port}\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("secure"));

    wait_for_record(&session, |summary| {
        summary.method == "GET"
            && summary.state == RecordState::Completed
            && summary.status == Some(200)
            && summary.connection_type == ConnectionType::Http
            && summary.url.starts_with("https://localhost:")
    })
    .await;
    let record = session
        .summaries()
        .into_iter()
        .find(|summary| summary.method == "GET")
        .map(|summary| session.record(&summary.id).unwrap())
        .unwrap();
    assert_eq!(
        record
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .total_bytes,
        Some(6)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn https_mitm_uses_http_upstream_proxy() {
    let temporary = tempfile::tempdir().unwrap();
    let data_dir = DataDir::new(reqlog::config::paths::data_dir_path_in(temporary.path()));
    init::initialize(&data_dir, false).unwrap();

    let upstream_port = spawn_https_target().await;
    let upstream_proxy = spawn_http_connect_proxy().await;
    let upstream = UpstreamProxy::parse(&format!("http://{upstream_proxy}")).unwrap();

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
            verify_tls: false,
            messages: RuntimeMessages::new(),
            activity: reqlog::proxy::ProxyActivity::default(),
            upstream: Some(upstream),
        },
    )
    .unwrap();

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(
            format!(
                "CONNECT localhost:{upstream_port} HTTP/1.1\r\nHost: localhost:{upstream_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let head = read_connect_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    let connector = tls_connector(&data_dir.ca_certificate());
    let server_name = ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(server_name, stream).await.unwrap();
    let request = format!(
        "GET /secure HTTP/1.1\r\nHost: localhost:{upstream_port}\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("secure"));

    wait_for_record(&session, |summary| {
        summary.method == "GET"
            && summary.state == RecordState::Completed
            && summary.status == Some(200)
            && summary.connection_type == ConnectionType::Http
            && summary.url.starts_with("https://localhost:")
    })
    .await;
}
