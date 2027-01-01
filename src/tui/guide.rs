use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::defs::ProxyDirection;
use crate::defs::policy::SOCKS_INTERCEPT_PORTS;
use crate::proxy::net::{AdvertisedAddress, lan_ipv4_interfaces, url_host};
use crate::tui::app::{GuideAddress, GuideInfo, GuideSource};

/// 根据代理方向、CA 与 HTTP/3 监听地址构建 IP 模式连接引导，包含连接 URL、二维码、网卡列表和可达性警告。
pub(crate) fn build_ip_guide(
    proxy_addr: SocketAddr,
    socks_addr: Option<SocketAddr>,
    direction: ProxyDirection,
    ca_addr: Option<SocketAddr>,
    ca_error: Option<String>,
    http3_addr: Option<SocketAddr>,
    ca_fingerprint_sha256: String,
) -> GuideInfo {
    let source = GuideSource {
        proxy_addr,
        socks_addr,
        direction,
        ca_addr,
        ca_error,
        http3_addr,
        ca_fingerprint_sha256,
    };
    let addresses = guide_addresses(&source);
    render_ip_guide(source, addresses, 0)
}

/// 在引导页的本机地址列表里切换到下一个地址，并重新生成地址、二维码和警告；不可切换时返回 `false`。
pub(crate) fn cycle_ip_guide_address(guide: &mut GuideInfo) -> bool {
    let Some(source) = guide.source.clone() else {
        return false;
    };
    if guide.addresses.len() < 2 {
        return false;
    }
    let next = (guide.selected_address + 1) % guide.addresses.len();
    let addresses = guide.addresses.clone();
    *guide = render_ip_guide(source, addresses, next);
    true
}

fn guide_addresses(source: &GuideSource) -> Vec<GuideAddress> {
    let endpoints = [
        Some(source.proxy_addr),
        source.socks_addr,
        source.ca_addr,
        source.http3_addr,
    ];
    let binds_unspecified = endpoints
        .into_iter()
        .flatten()
        .any(|address| address.ip().is_unspecified());
    if binds_unspecified {
        let interfaces = lan_ipv4_interfaces()
            .into_iter()
            .map(|interface| GuideAddress {
                interface: interface.name,
                ip: IpAddr::V4(interface.ip),
            })
            .collect::<Vec<_>>();
        if !interfaces.is_empty() {
            return interfaces;
        }
        return vec![GuideAddress {
            interface: "loopback".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        }];
    }
    let ip = source.proxy_addr.ip();
    vec![GuideAddress {
        interface: if ip.is_loopback() { "loopback" } else { "bind" }.to_owned(),
        ip,
    }]
}

fn resolve_address(bind: SocketAddr, selected_ip: IpAddr) -> AdvertisedAddress {
    if bind.ip().is_unspecified() {
        AdvertisedAddress {
            ip: selected_ip,
            local_only: selected_ip.is_loopback(),
        }
    } else {
        AdvertisedAddress {
            ip: bind.ip(),
            local_only: bind.ip().is_loopback(),
        }
    }
}

pub(crate) fn render_ip_guide(
    source: GuideSource,
    addresses: Vec<GuideAddress>,
    selected_address: usize,
) -> GuideInfo {
    let selected_address = selected_address.min(addresses.len().saturating_sub(1));
    let selected_ip = addresses
        .get(selected_address)
        .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |address| address.ip);
    let advertised = resolve_address(source.proxy_addr, selected_ip);
    let host = url_host(advertised.ip);
    let port = source.proxy_addr.port();
    let (proxy_label, proxy_url, proxy_usage, proxy_env_command) = match source.direction {
        ProxyDirection::Forward => {
            let proxy_url = format!("http://{host}:{port}");
            let env_command =
                format!("export HTTP_PROXY={proxy_url}\nexport HTTPS_PROXY={proxy_url}");
            (
                format!("{host}:{port}"),
                proxy_url,
                format!("Set the client's HTTP proxy to {host}:{port}."),
                Some(env_command),
            )
        }
        ProxyDirection::Reverse => (
            format!("http://{host}:{port}/"),
            format!("http://{host}:{port}/"),
            format!(
                "Open http://{host}:{port}/ from the client directly; no proxy setting is needed."
            ),
            None,
        ),
    };

    let ca_url = source.ca_addr.map(|address| {
        let advertised = resolve_address(address, selected_ip);
        format!("http://{}:{}/", url_host(advertised.ip), address.port())
    });
    let http3_url = source.http3_addr.map(|address| {
        let advertised = resolve_address(address, selected_ip);
        format!("https://{}:{}/", url_host(advertised.ip), address.port())
    });
    let socks_label = source.socks_addr.map(|address| {
        let advertised = resolve_address(address, selected_ip);
        format!("{}:{}", url_host(advertised.ip), address.port())
    });
    let mut warnings = Vec::new();
    if advertised.local_only {
        warnings.push("The proxy address is reachable only from this machine.".to_owned());
    }
    if let Some(address) = source.ca_addr
        && resolve_address(address, selected_ip).local_only
    {
        warnings.push("The CA download page is reachable only from this machine.".to_owned());
    }
    if source
        .socks_addr
        .is_some_and(|address| resolve_address(address, selected_ip).local_only)
    {
        warnings.push("The SOCKS5 proxy address is reachable only from this machine.".to_owned());
    }
    if let Some(address) = source.http3_addr
        && resolve_address(address, selected_ip).local_only
    {
        warnings.push(
            "The HTTP/3 reverse-proxy address is reachable only from this machine.".to_owned(),
        );
    }
    if source.direction == ProxyDirection::Forward {
        warnings.push(
            "IP mode is an explicit HTTP/SOCKS proxy: apps that ignore the proxy setting, pin certificates, or use HTTP/3/QUIC are not captured."
                .to_owned(),
        );
        if source.socks_addr.is_some() {
            let ports = SOCKS_INTERCEPT_PORTS
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            warnings.push(format!(
                "SOCKS5 captures TCP connections to ports {ports}; other ports are tunneled without capture."
            ));
            warnings.push(
                "iOS Wi-Fi settings only accept an HTTP proxy and cannot configure SOCKS5; set SOCKS5 inside an app if needed."
                    .to_owned(),
            );
        }
    } else if source.http3_addr.is_none() {
        warnings.push(
            "Reverse mode only captures requests sent directly to this URL; it is not a proxy or VPN."
                .to_owned(),
        );
    }
    if source.ca_addr.is_some() {
        warnings.push(
            "The IP-mode proxy and CA download service are reachable over the network and have no authentication; use them only on a trusted network."
                .to_owned(),
        );
    } else {
        warnings.push(
            "The IP-mode proxy is reachable over the network and has no authentication; use it only on a trusted network."
                .to_owned(),
        );
    }
    let qr_proxy_lines = match qr_lines(&proxy_url) {
        Ok(lines) => lines,
        Err(error) => {
            warnings.push(format!("Could not generate the proxy QR code: {error}"));
            Vec::new()
        }
    };
    let qr_ca_lines = match &ca_url {
        Some(url) => match qr_lines(url) {
            Ok(lines) => lines,
            Err(error) => {
                warnings.push(format!("Could not generate the CA QR code: {error}"));
                Vec::new()
            }
        },
        None => Vec::new(),
    };

    GuideInfo {
        proxy_label,
        proxy_url,
        proxy_usage,
        proxy_env_command,
        socks_label,
        http3_url,
        ca_url,
        ca_fingerprint_sha256: source.ca_fingerprint_sha256.clone(),
        qr_proxy_lines,
        qr_ca_lines,
        warnings,
        ca_error: source.ca_error.clone(),
        addresses,
        selected_address,
        source: Some(source),
    }
}

fn qr_lines(url: &str) -> Result<Vec<String>, String> {
    use qrcode::render::unicode::Dense1x2;

    let code = qrcode::QrCode::new(url.as_bytes()).map_err(|error| error.to_string())?;
    let image = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .module_dimensions(1, 1)
        .build();
    Ok(image.lines().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> GuideSource {
        GuideSource {
            proxy_addr: "0.0.0.0:28600".parse().unwrap(),
            socks_addr: Some("0.0.0.0:28601".parse().unwrap()),
            direction: ProxyDirection::Forward,
            ca_addr: Some("0.0.0.0:28602".parse().unwrap()),
            ca_error: None,
            http3_addr: None,
            ca_fingerprint_sha256: "00".repeat(32),
        }
    }

    fn addresses() -> Vec<GuideAddress> {
        vec![
            GuideAddress {
                interface: "en0".to_owned(),
                ip: "192.168.1.5".parse().unwrap(),
            },
            GuideAddress {
                interface: "en1".to_owned(),
                ip: "10.0.0.8".parse().unwrap(),
            },
        ]
    }

    #[test]
    fn cycling_addresses_rebuilds_urls_qr_codes_and_labels() {
        let mut guide = render_ip_guide(source(), addresses(), 0);
        assert_eq!(guide.proxy_label, "192.168.1.5:28600");
        assert_eq!(guide.ca_url.as_deref(), Some("http://192.168.1.5:28602/"));
        assert_eq!(guide.socks_label.as_deref(), Some("192.168.1.5:28601"));

        assert!(cycle_ip_guide_address(&mut guide));
        assert_eq!(guide.selected_address, 1);
        assert_eq!(guide.proxy_label, "10.0.0.8:28600");
        assert_eq!(guide.proxy_url, "http://10.0.0.8:28600");
        assert_eq!(guide.ca_url.as_deref(), Some("http://10.0.0.8:28602/"));
        assert_eq!(guide.socks_label.as_deref(), Some("10.0.0.8:28601"));
        assert_eq!(guide.addresses, addresses());
        assert!(!guide.qr_proxy_lines.is_empty());

        assert!(cycle_ip_guide_address(&mut guide));
        assert_eq!(guide.selected_address, 0);
        assert_eq!(guide.proxy_label, "192.168.1.5:28600");
    }

    #[test]
    fn single_address_cannot_cycle() {
        let mut guide = render_ip_guide(source(), addresses()[..1].to_vec(), 0);
        assert!(!cycle_ip_guide_address(&mut guide));
        assert_eq!(guide.selected_address, 0);
    }
}
