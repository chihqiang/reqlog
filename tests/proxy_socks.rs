use fast_socks5::client::{Config as Socks5Config, Socks5Stream};
use reqlog::proxy::socks::{SocksProxyConfig, start_socks_proxy};
use reqlog::session::RuntimeMessages;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socks_proxy_tunnels_ports_without_http_interception() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    tokio::spawn(async move {
        let Ok((mut stream, _)) = upstream.accept().await else {
            return;
        };
        let mut payload = [0_u8; 4];
        if stream.read_exact(&mut payload).await.is_ok() {
            let _ = stream.write_all(&payload).await;
        }
    });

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

    let mut stream = Socks5Stream::connect(
        socks_addr,
        "127.0.0.1".to_owned(),
        upstream_port,
        Socks5Config::default(),
    )
    .await
    .unwrap();
    stream.write_all(b"ping").await.unwrap();
    let mut payload = [0_u8; 4];
    stream.read_exact(&mut payload).await.unwrap();

    assert_eq!(&payload, b"ping");
}
