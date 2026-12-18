use std::net::SocketAddr;

use crate::config::ProxyDirection;
use crate::proxy::net::{advertised_address, url_host};
use crate::proxy::socks::SOCKS_INTERCEPT_PORTS;
use crate::tui::app::GuideInfo;

/// 根据代理方向、CA 与 HTTP/3 监听地址构建 IP 模式连接引导，包含连接 URL、二维码和可达性等警告。
pub(crate) fn build_ip_guide(
    proxy_addr: SocketAddr,
    socks_addr: Option<SocketAddr>,
    direction: ProxyDirection,
    ca_addr: Option<SocketAddr>,
    ca_bound: bool,
    ca_error: Option<String>,
    http3_addr: Option<SocketAddr>,
) -> GuideInfo {
    let advertised = advertised_address(proxy_addr);
    let host = url_host(advertised.ip);
    let port = proxy_addr.port();
    let (proxy_label, proxy_usage) = match direction {
        ProxyDirection::Forward => (
            format!("{host}:{port}"),
            format!("Set the client's HTTP proxy to {host}:{port}."),
        ),
        ProxyDirection::Reverse => (
            format!("http://{host}:{port}/"),
            format!(
                "Open http://{host}:{port}/ from the client directly; no proxy setting is needed."
            ),
        ),
    };

    let ca_url = ca_addr.filter(|_| ca_bound).map(|address| {
        let advertised = advertised_address(address);
        format!("http://{}:{}/", url_host(advertised.ip), address.port())
    });
    let http3_url = http3_addr.map(|address| {
        let advertised = advertised_address(address);
        format!("https://{}:{}/", url_host(advertised.ip), address.port())
    });
    let socks_label = socks_addr.map(|address| {
        let advertised = advertised_address(address);
        format!("{}:{}", url_host(advertised.ip), address.port())
    });
    let mut warnings = Vec::new();
    if advertised.local_only {
        warnings.push("The proxy address is reachable only from this machine.".to_owned());
    }
    if ca_bound
        && let Some(address) = ca_addr
        && advertised_address(address).local_only
    {
        warnings.push("The CA download page is reachable only from this machine.".to_owned());
    }
    if socks_addr.is_some_and(|address| advertised_address(address).local_only) {
        warnings.push("The SOCKS5 proxy address is reachable only from this machine.".to_owned());
    }
    if let Some(address) = http3_addr
        && advertised_address(address).local_only
    {
        warnings.push(
            "The HTTP/3 reverse-proxy address is reachable only from this machine.".to_owned(),
        );
    }
    if direction == ProxyDirection::Forward {
        warnings.push(
            "IP mode is an explicit HTTP/SOCKS proxy: apps that ignore the proxy setting, pin certificates, or use HTTP/3/QUIC are not captured."
                .to_owned(),
        );
        if socks_addr.is_some() {
            let ports = SOCKS_INTERCEPT_PORTS
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            warnings.push(format!(
                "SOCKS5 captures TCP connections to ports {ports}; other ports are tunneled without capture."
            ));
        }
    } else if http3_addr.is_none() {
        warnings.push(
            "Reverse mode only captures requests sent directly to this URL; it is not a proxy or VPN."
                .to_owned(),
        );
    }
    warnings.push(
        "The IP-mode proxy and CA download service are reachable over the network and have no authentication; use them only on a trusted network."
            .to_owned(),
    );
    let qr_lines = match &ca_url {
        Some(url) => match qr_lines(url) {
            Ok(lines) => lines,
            Err(error) => {
                warnings.push(format!("Could not generate the QR code: {error}"));
                Vec::new()
            }
        },
        None => Vec::new(),
    };

    GuideInfo {
        proxy_label,
        proxy_usage,
        socks_label,
        http3_url,
        ca_url,
        qr_lines,
        warnings,
        ca_error,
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
