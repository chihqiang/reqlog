use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// 客户端可用于 IP 模式服务的地址。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvertisedAddress {
    /// 向用户显示的地址。
    pub ip: IpAddr,
    /// 该地址是否只能从本机访问。
    pub local_only: bool,
}

/// 本机可用于局域网访问的 IPv4 接口地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanInterface {
    /// 网卡名称，例如 `en0`。
    pub name: String,
    /// 网卡的 IPv4 地址。
    pub ip: Ipv4Addr,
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
    lan_ipv4_interfaces()
        .into_iter()
        .next()
        .map(|interface| interface.ip)
}

/// 返回所有非回环、非链路本地的 IPv4 接口地址，按更可能用于局域网的顺序排序。
pub fn lan_ipv4_interfaces() -> Vec<LanInterface> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut candidates = interfaces
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() => {
                Some(LanInterface {
                    name: interface.name,
                    ip,
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    sort_lan_interfaces(&mut candidates);
    candidates
}

fn sort_lan_interfaces(candidates: &mut [LanInterface]) {
    candidates.sort_by_key(|interface| {
        let preferred_name = interface.name.starts_with("en")
            || interface.name.starts_with("eth")
            || interface.name.starts_with("wl");
        (
            !interface.ip.is_private(),
            !preferred_name,
            interface.name.clone(),
            interface.ip,
        )
    });
}

/// 格式化 IP 地址以便嵌入 URL。
pub fn url_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(name: &str, ip: &str) -> LanInterface {
        LanInterface {
            name: name.to_owned(),
            ip: ip.parse().unwrap(),
        }
    }

    #[test]
    fn interface_sort_prefers_private_standard_names_then_name_and_ip() {
        let mut interfaces = vec![
            interface("utun3", "100.64.0.1"),
            interface("en1", "10.0.0.8"),
            interface("en0", "8.8.4.4"),
            interface("en0", "192.168.1.5"),
        ];
        sort_lan_interfaces(&mut interfaces);
        let ordered = interfaces
            .iter()
            .map(|interface| (interface.name.as_str(), interface.ip.to_string()))
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            [
                ("en0", "192.168.1.5".to_owned()),
                ("en1", "10.0.0.8".to_owned()),
                ("en0", "8.8.4.4".to_owned()),
                ("utun3", "100.64.0.1".to_owned()),
            ]
        );
    }
}
