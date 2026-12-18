use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// 客户端可用于 IP 模式服务的地址。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvertisedAddress {
    /// 向用户显示的地址。
    pub ip: IpAddr,
    /// 该地址是否只能从本机访问。
    pub local_only: bool,
}

/// 为绑定到 `bind` 的监听器选择可用地址。
pub fn advertised_address(bind: SocketAddr) -> AdvertisedAddress {
    if bind.ip().is_unspecified() {
        if let Some(ip) = detect_lan_ipv4() {
            return AdvertisedAddress {
                ip: IpAddr::V4(ip),
                local_only: false,
            };
        }
        return AdvertisedAddress {
            ip: if bind.is_ipv6() {
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            } else {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            },
            local_only: true,
        };
    }
    AdvertisedAddress {
        ip: bind.ip(),
        local_only: bind.ip().is_loopback(),
    }
}

/// 查找非回环、非链路本地的 IPv4 地址，优先选择私有网段。
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let interfaces = if_addrs::get_if_addrs().ok()?;
    let mut candidates = interfaces
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() => {
                Some((interface.name, ip))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(name, ip)| {
        let preferred_name =
            name.starts_with("en") || name.starts_with("eth") || name.starts_with("wl");
        (!ip.is_private(), !preferred_name)
    });
    candidates.into_iter().next().map(|(_, ip)| ip)
}

/// 格式化 IP 地址以便嵌入 URL。
pub fn url_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}
