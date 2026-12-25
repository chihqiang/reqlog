use std::time::Duration;

/// 系统代理模式或 IP 模式使用的代理方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyDirection {
    /// 正向代理模式。
    Forward,
    /// 使用固定上游的反向代理模式。
    Reverse,
}

/// HTTPS 主机使用的处理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslAction {
    /// 对该主机拦截并解密 HTTPS。
    Decrypt,
    /// 以隧道方式转发 CONNECT 流量，不进行解密。
    Tunnel,
}

/// 当前内置的代理方向。
pub const PROXY_DIRECTION: ProxyDirection = ProxyDirection::Forward;
/// 当前内置的 HTTPS 默认处理动作。
pub const SSL_ACTION: SslAction = SslAction::Decrypt;
/// 当前内置的上游 TLS 证书校验开关。
pub const OUTBOUND_TLS_VERIFY: bool = true;
/// 当前内置的反向代理上游 URL。
pub const REVERSE_UPSTREAM: &str = "";
/// 当前内置的反向代理 Host 保留开关。
pub const REVERSE_PRESERVE_HOST: bool = false;
/// 通过 SOCKS5 桥接到 HTTP 代理进行拦截捕获的默认目标端口。
pub const SOCKS_INTERCEPT_PORTS: [u16; 4] = [80, 443, 8080, 8443];
/// 上游代理/目标连接及握手超时时间。
pub const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
