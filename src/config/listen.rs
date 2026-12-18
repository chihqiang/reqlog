use std::net::{IpAddr, Ipv4Addr, SocketAddr};

const fn ipv4(octets: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3])),
        port,
    )
}

/// 系统代理模式的 HTTP/HTTPS 监听地址。
pub const SYSTEM_LISTEN: SocketAddr = ipv4([127, 0, 0, 1], 28600);
/// 系统代理模式的 SOCKS5 监听地址。
pub const SYSTEM_SOCKS_LISTEN: SocketAddr = ipv4([127, 0, 0, 1], 28601);
/// IP 模式正向流量的监听地址。
pub const IP_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], 28602);
/// IP 模式正向流量的 SOCKS5 监听地址。
pub const IP_SOCKS_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], 28603);
/// IP 模式 CA 下载服务的监听地址。
pub const CA_HTTP_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], 28604);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_ports_are_distinct() {
        let mut ports = vec![
            SYSTEM_LISTEN.port(),
            SYSTEM_SOCKS_LISTEN.port(),
            IP_LISTEN.port(),
            IP_SOCKS_LISTEN.port(),
            CA_HTTP_LISTEN.port(),
        ];
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 5);
    }

    #[test]
    fn listener_ports_follow_the_fixed_sequence() {
        assert_eq!(SYSTEM_LISTEN.port(), 28600);
        assert_eq!(SYSTEM_SOCKS_LISTEN.port(), 28601);
        assert_eq!(IP_LISTEN.port(), 28602);
        assert_eq!(IP_SOCKS_LISTEN.port(), 28603);
        assert_eq!(CA_HTTP_LISTEN.port(), 28604);
    }
}
