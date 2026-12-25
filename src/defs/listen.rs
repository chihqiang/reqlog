use std::net::{IpAddr, Ipv4Addr, SocketAddr};

const fn ipv4(octets: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3])),
        port,
    )
}

/// HTTP/HTTPS 代理端口；`system` 与 `ip` 模式共用同一端口号，绑定地址不同。
pub const HTTP_PORT: u16 = 28600;
/// SOCKS5 代理端口；`system` 与 `ip` 模式共用同一端口号，绑定地址不同。
pub const SOCKS_PORT: u16 = 28601;
/// CA 下载服务端口。
pub const CA_HTTP_PORT: u16 = 28602;

/// 系统代理模式的 HTTP/HTTPS 监听地址（仅回环）。
pub const SYSTEM_LISTEN: SocketAddr = ipv4([127, 0, 0, 1], HTTP_PORT);
/// 系统代理模式的 SOCKS5 监听地址（仅回环）。
pub const SYSTEM_SOCKS_LISTEN: SocketAddr = ipv4([127, 0, 0, 1], SOCKS_PORT);
/// IP 模式正向流量的 HTTP/HTTPS 监听地址（所有网卡）。
pub const IP_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], HTTP_PORT);
/// IP 模式正向流量的 SOCKS5 监听地址（所有网卡）。
pub const IP_SOCKS_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], SOCKS_PORT);
/// IP 模式 CA 下载服务的监听地址。
pub const CA_HTTP_LISTEN: SocketAddr = ipv4([0, 0, 0, 0], CA_HTTP_PORT);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_ports_are_distinct() {
        let mut ports = vec![HTTP_PORT, SOCKS_PORT, CA_HTTP_PORT];
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 3);
    }

    #[test]
    fn system_and_ip_modes_share_ports_with_distinct_bind_addresses() {
        assert_eq!(SYSTEM_LISTEN.port(), IP_LISTEN.port());
        assert_eq!(SYSTEM_SOCKS_LISTEN.port(), IP_SOCKS_LISTEN.port());
        assert!(SYSTEM_LISTEN.ip().is_loopback());
        assert!(SYSTEM_SOCKS_LISTEN.ip().is_loopback());
        assert!(IP_LISTEN.ip().is_unspecified());
        assert!(IP_SOCKS_LISTEN.ip().is_unspecified());
        assert!(CA_HTTP_LISTEN.ip().is_unspecified());
    }

    #[test]
    fn listener_ports_follow_the_fixed_sequence() {
        assert_eq!(HTTP_PORT, 28600);
        assert_eq!(SOCKS_PORT, 28601);
        assert_eq!(CA_HTTP_PORT, 28602);
        assert_eq!(SYSTEM_LISTEN.port(), 28600);
        assert_eq!(IP_LISTEN.port(), 28600);
        assert_eq!(SYSTEM_SOCKS_LISTEN.port(), 28601);
        assert_eq!(IP_SOCKS_LISTEN.port(), 28601);
        assert_eq!(CA_HTTP_LISTEN.port(), 28602);
    }
}
