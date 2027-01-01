use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use fast_socks5::ReplyError;
use fast_socks5::Socks5Command;
use fast_socks5::SocksError;
use fast_socks5::server::{Socks5ServerProtocol, run_tcp_proxy, states};
use fast_socks5::util::target_addr::TargetAddr;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream, lookup_host};

use crate::defs::limits::TUNNEL_BUFFER_BYTES;
use crate::defs::policy::UPSTREAM_CONNECT_TIMEOUT;
use crate::proxy::activity::ProxyActivity;
use crate::proxy::upstream::connect_via_http_proxy;
use crate::session::RuntimeMessages;

/// 启动 SOCKS5 代理所需的配置。
pub struct SocksProxyConfig {
    /// 已绑定在本机的 SOCKS5 监听器。
    pub listener: TcpListener,
    /// 本机 HTTP 正向代理地址，SOCKS CONNECT 会桥接到它。
    pub http_proxy: SocketAddr,
    /// 需要交给 HTTP 代理进行解码和捕获的目标端口。
    pub intercept_ports: Vec<u16>,
    /// 为真时所有目标端口都交给 HTTP 代理转发（直通模式用于串接上游代理）。
    pub bridge_all: bool,
    /// 运行时诊断信息。
    pub messages: RuntimeMessages,
    /// 客户端连通性统计。
    pub activity: ProxyActivity,
}

/// 启动 SOCKS5 监听器；非捕获端口的 TCP 连接会直接透明转发，
/// 捕获端口会桥接到本机 HTTP 代理，以复用 TLS MITM 和 WebSocket 捕获。
pub fn start_socks_proxy(config: SocksProxyConfig) {
    let SocksProxyConfig {
        listener,
        http_proxy,
        intercept_ports,
        bridge_all,
        messages,
        activity,
    } = config;
    let http_proxy = internal_http_proxy_address(http_proxy);
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let _ = stream.set_nodelay(true);
                    activity.record_socks_connection(peer);
                    let intercept_ports = intercept_ports.clone();
                    tokio::spawn(async move {
                        let _ = handle_connection(stream, http_proxy, &intercept_ports, bridge_all)
                            .await;
                    });
                }
                Err(error) => {
                    messages.push(format!("SOCKS5 listener stopped: {error}"));
                    break;
                }
            }
        }
    });
}

fn internal_http_proxy_address(address: SocketAddr) -> SocketAddr {
    if !address.ip().is_unspecified() {
        return address;
    }
    let ip = if address.is_ipv6() {
        IpAddr::V6(Ipv6Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    };
    SocketAddr::new(ip, address.port())
}

async fn handle_connection(
    stream: TcpStream,
    http_proxy: SocketAddr,
    intercept_ports: &[u16],
    bridge_all: bool,
) -> Result<(), SocksError> {
    let protocol = Socks5ServerProtocol::accept_no_auth(stream).await?;
    let (protocol, command, target) = protocol.read_command().await?;
    if command != Socks5Command::TCPConnect {
        protocol
            .reply_error(&ReplyError::CommandNotSupported)
            .await?;
        return Ok(());
    }

    let target_port = match &target {
        TargetAddr::Ip(address) => address.port(),
        TargetAddr::Domain(_, port) => *port,
    };
    if bridge_all || intercept_ports.contains(&target_port) {
        bridge_through_http_proxy(protocol, http_proxy, &target).await
    } else {
        let target = match target {
            TargetAddr::Domain(domain, port) => {
                let addresses = match lookup_host((domain.as_str(), port)).await {
                    Ok(addresses) => addresses.collect::<Vec<_>>(),
                    Err(_) => Vec::new(),
                };
                match addresses
                    .iter()
                    .find(|address| address.is_ipv4())
                    .or_else(|| addresses.first())
                {
                    Some(address) => TargetAddr::Ip(*address),
                    None => {
                        let _ = protocol.reply_error(&ReplyError::HostUnreachable).await;
                        return Ok(());
                    }
                }
            }
            TargetAddr::Ip(_) => target,
        };
        run_tcp_proxy(protocol, &target, UPSTREAM_CONNECT_TIMEOUT, true).await?;
        Ok(())
    }
}

async fn bridge_through_http_proxy<S>(
    protocol: Socks5ServerProtocol<S, states::CommandRead>,
    http_proxy: SocketAddr,
    target: &TargetAddr,
) -> Result<(), SocksError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = target.to_string();
    let mut upstream = match connect_via_http_proxy(http_proxy, &authority).await {
        Ok(upstream) => upstream,
        Err(_) => {
            let _ = protocol.reply_error(&ReplyError::ConnectionRefused).await;
            return Ok(());
        }
    };

    let mut client = protocol
        .reply_success(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await?;
    tokio::io::copy_bidirectional_with_sizes(
        &mut client,
        &mut upstream,
        TUNNEL_BUFFER_BYTES,
        TUNNEL_BUFFER_BYTES,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defs::listen::HTTP_PORT;

    #[test]
    fn unspecified_http_proxy_address_uses_loopback() {
        let port = HTTP_PORT;
        assert_eq!(
            internal_http_proxy_address(format!("0.0.0.0:{port}").parse().unwrap()),
            format!("127.0.0.1:{port}").parse().unwrap()
        );
        assert_eq!(
            internal_http_proxy_address(format!("[::]:{port}").parse().unwrap()),
            format!("[::1]:{port}").parse().unwrap()
        );
        assert_eq!(
            internal_http_proxy_address(format!("192.0.2.1:{port}").parse().unwrap()),
            format!("192.0.2.1:{port}").parse().unwrap()
        );
    }
}
