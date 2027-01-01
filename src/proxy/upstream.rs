use std::fmt;
use std::future::Future;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use fast_socks5::Socks5Command;
use fast_socks5::client::{Config as Socks5Config, Socks5Stream};
use fast_socks5::util::target_addr::ToTargetAddr;
use hyper::Uri;
use hyper_util::client::legacy::connect::Connected;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tower_service::Service;
use url::{Host, Url};

use crate::defs::limits::MAX_UPSTREAM_CONNECT_HEAD_BYTES;
use crate::defs::policy::UPSTREAM_CONNECT_TIMEOUT;
use crate::proxy::ProxyError;

/// 手动指定的 HTTP 或 SOCKS5 上游代理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamProxy {
    /// HTTP CONNECT 代理。
    Http {
        /// 代理主机。
        host: String,
        /// 代理端口。
        port: u16,
    },
    /// SOCKS5 代理。
    Socks5 {
        /// 代理主机。
        host: String,
        /// 代理端口。
        port: u16,
    },
}

impl UpstreamProxy {
    /// 解析 `http://host:port` 或 `socks5://host:port` 形式的上游代理。
    pub fn parse(value: &str) -> Result<Self, ProxyError> {
        let url = Url::parse(value)
            .map_err(|error| ProxyError::UpstreamProxy(format!("{value}: {error}")))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(ProxyError::UpstreamProxy(
                "authentication is not supported".to_owned(),
            ));
        }
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err(ProxyError::UpstreamProxy(
                "a path, query, or fragment is not supported".to_owned(),
            ));
        }

        let default_port = match url.scheme() {
            "http" => 80,
            "socks5" | "socks5h" => 1080,
            scheme => {
                return Err(ProxyError::UpstreamProxy(format!(
                    "unsupported scheme `{scheme}`; use http:// or socks5://"
                )));
            }
        };
        let host = match url.host() {
            Some(Host::Domain(domain)) => domain.to_owned(),
            Some(Host::Ipv4(address)) => address.to_string(),
            Some(Host::Ipv6(address)) => address.to_string(),
            None => {
                return Err(ProxyError::UpstreamProxy(
                    "the proxy host is missing".to_owned(),
                ));
            }
        };
        let port = url.port().unwrap_or(default_port);
        if port == 0 {
            return Err(ProxyError::UpstreamProxy(
                "the proxy port must not be 0".to_owned(),
            ));
        }

        Ok(match url.scheme() {
            "http" => Self::Http { host, port },
            _ => Self::Socks5 { host, port },
        })
    }

    /// 通过上游代理建立到目标主机的 TCP 连接。
    pub(crate) async fn connect(
        &self,
        target_host: &str,
        target_port: u16,
    ) -> io::Result<UpstreamStream> {
        match self {
            Self::Http { host, port } => {
                let proxy = resolve_first(host, *port).await?;
                let stream =
                    connect_via_http_proxy(proxy, &target_authority(target_host, target_port))
                        .await?;
                Ok(UpstreamStream::http(stream))
            }
            Self::Socks5 { host, port } => {
                let proxy = resolve_first(host, *port).await?;
                let stream = timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(proxy))
                    .await
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::TimedOut, "SOCKS5 proxy connection timed out")
                    })??;
                stream.set_nodelay(true)?;
                let target = (strip_brackets(target_host), target_port).to_target_addr()?;
                let mut stream = Socks5Stream::use_stream(stream, None, Socks5Config::default())
                    .await
                    .map_err(io::Error::other)?;
                stream
                    .request(Socks5Command::TCPConnect, target)
                    .await
                    .map_err(io::Error::other)?;
                Ok(UpstreamStream::socks(stream))
            }
        }
    }
}

impl fmt::Display for UpstreamProxy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (scheme, host, port) = match self {
            Self::Http { host, port } => ("http", host, port),
            Self::Socks5 { host, port } => ("socks5", host, port),
        };
        if host.parse::<Ipv6Addr>().is_ok() {
            write!(formatter, "{scheme}://[{host}]:{port}")
        } else {
            write!(formatter, "{scheme}://{host}:{port}")
        }
    }
}

/// 到上游目标的 TCP 连接。
pub(crate) enum UpstreamStream {
    /// 通过 HTTP CONNECT 建立的隧道。
    Http(TcpStream),
    /// 通过 SOCKS5 建立的连接。
    Socks(Socks5Stream<TcpStream>),
}

impl UpstreamStream {
    fn http(stream: TcpStream) -> Self {
        Self::Http(stream)
    }

    fn socks(stream: Socks5Stream<TcpStream>) -> Self {
        Self::Socks(stream)
    }
}

impl hyper_util::client::legacy::connect::Connection for UpstreamStream {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl AsyncRead for UpstreamStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Socks(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for UpstreamStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_write(context, buffer),
            Self::Socks(stream) => Pin::new(stream).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_flush(context),
            Self::Socks(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Socks(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}

/// 为 hyper 客户端构建通过上游代理转发请求的连接器。
#[derive(Clone)]
pub(crate) struct UpstreamConnector {
    upstream: Arc<UpstreamProxy>,
}

impl UpstreamConnector {
    pub(crate) fn new(upstream: UpstreamProxy) -> Self {
        Self {
            upstream: Arc::new(upstream),
        }
    }
}

impl Service<Uri> for UpstreamConnector {
    type Response = TokioIo<UpstreamStream>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let upstream = Arc::clone(&self.upstream);
        let host = uri.host().map(str::to_owned);
        let port = uri.port_u16().or_else(|| match uri.scheme_str() {
            Some("https") => Some(443),
            Some("http") => Some(80),
            _ => None,
        });
        Box::pin(async move {
            let host = host.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "target host is missing")
            })?;
            let port = port.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "target port is missing")
            })?;
            let stream = upstream.connect(&host, port).await?;
            Ok(TokioIo::new(stream))
        })
    }
}

async fn resolve_first(host: &str, port: u16) -> io::Result<SocketAddr> {
    lookup_host((strip_brackets(host), port))
        .await?
        .next()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                format!("no address found for {host}"),
            )
        })
}

pub(super) async fn connect_via_http_proxy(
    proxy: SocketAddr,
    authority: &str,
) -> io::Result<TcpStream> {
    let operation = async {
        let mut stream = TcpStream::connect(proxy).await?;
        stream.set_nodelay(true)?;
        let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let head = read_http_head(&mut stream).await?;
        let first_line = head.lines().next().unwrap_or_default();
        if !first_line
            .split_whitespace()
            .nth(1)
            .is_some_and(|status| status == "200")
        {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("HTTP proxy rejected CONNECT: {first_line}"),
            ));
        }
        Ok(stream)
    };
    timeout(UPSTREAM_CONNECT_TIMEOUT, operation)
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP proxy CONNECT handshake timed out",
            )
        })?
}

async fn read_http_head(stream: &mut TcpStream) -> io::Result<String> {
    let mut head = Vec::new();
    loop {
        if head.len() >= MAX_UPSTREAM_CONNECT_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP proxy CONNECT response head is too large",
            ));
        }
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await?;
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            return String::from_utf8(head)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        }
    }
}

fn target_authority(host: &str, port: u16) -> String {
    let host = strip_brackets(host);
    if host.parse::<Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_urls_are_parsed() {
        assert!(matches!(
            UpstreamProxy::parse("http://127.0.0.1:7897"),
            Ok(UpstreamProxy::Http { .. })
        ));
        assert!(matches!(
            UpstreamProxy::parse("socks5://localhost"),
            Ok(UpstreamProxy::Socks5 { port: 1080, .. })
        ));
        assert!(matches!(
            UpstreamProxy::parse("socks5h://[::1]:1081"),
            Ok(UpstreamProxy::Socks5 { .. })
        ));
        assert!(UpstreamProxy::parse("https://127.0.0.1:7897").is_err());
        assert!(UpstreamProxy::parse("http://user:pass@127.0.0.1:7897").is_err());
        assert!(UpstreamProxy::parse("http://127.0.0.1:7897/path").is_err());
    }

    #[test]
    fn target_authorities_keep_ipv6_brackets() {
        assert_eq!(target_authority("example.com", 443), "example.com:443");
        assert_eq!(target_authority("[::1]", 443), "[::1]:443");
    }
}
