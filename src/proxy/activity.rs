use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};

/// 共享的客户端连通性统计，用于在引导页确认代理是否收到手机或其他设备的流量。
#[derive(Debug, Clone, Default)]
pub struct ProxyActivity {
    inner: Arc<Mutex<ActivityState>>,
}

#[derive(Debug, Default)]
struct ActivityState {
    forward_requests: u64,
    forward_last: Option<String>,
    socks_connections: u64,
    socks_last: Option<String>,
    ca_requests: u64,
    ca_last: Option<String>,
    revision: u64,
}

/// 某一时刻的客户端连通性快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyActivitySnapshot {
    /// 收到的 HTTP 代理请求数（包含 CONNECT）。
    pub forward_requests: u64,
    /// 最近一次 HTTP 代理请求的客户端地址。
    pub forward_last: Option<String>,
    /// 收到的 SOCKS5 TCP 连接数。
    pub socks_connections: u64,
    /// 最近一次 SOCKS5 连接的客户端地址。
    pub socks_last: Option<String>,
    /// 收到的 CA 下载服务请求数。
    pub ca_requests: u64,
    /// 最近一次 CA 下载服务请求的客户端地址。
    pub ca_last: Option<String>,
}

impl ProxyActivity {
    /// 记录一次 HTTP 正向代理请求。
    pub fn record_forward_request(&self, client: SocketAddr) {
        let mut state = lock(&self.inner);
        state.forward_requests = state.forward_requests.saturating_add(1);
        state.forward_last = Some(client.to_string());
        state.revision = state.revision.wrapping_add(1);
    }

    /// 记录一次 SOCKS5 TCP 连接。
    pub fn record_socks_connection(&self, client: SocketAddr) {
        let mut state = lock(&self.inner);
        state.socks_connections = state.socks_connections.saturating_add(1);
        state.socks_last = Some(client.to_string());
        state.revision = state.revision.wrapping_add(1);
    }

    /// 记录一次 CA 下载服务请求。
    pub fn record_ca_request(&self, client: SocketAddr) {
        let mut state = lock(&self.inner);
        state.ca_requests = state.ca_requests.saturating_add(1);
        state.ca_last = Some(client.to_string());
        state.revision = state.revision.wrapping_add(1);
    }

    /// 返回当前连通性统计快照。
    pub fn snapshot(&self) -> ProxyActivitySnapshot {
        let state = lock(&self.inner);
        ProxyActivitySnapshot {
            forward_requests: state.forward_requests,
            forward_last: state.forward_last.clone(),
            socks_connections: state.socks_connections,
            socks_last: state.socks_last.clone(),
            ca_requests: state.ca_requests,
            ca_last: state.ca_last.clone(),
        }
    }

    /// 返回在收到任意客户端请求时递增的修订号，用于触发 TUI 重绘。
    pub fn revision(&self) -> u64 {
        lock(&self.inner).revision
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_counts_last_client_and_revision() {
        let activity = ProxyActivity::default();
        let client = "192.168.1.23:51234".parse().unwrap();
        let other = "192.168.1.24:60000".parse().unwrap();

        activity.record_forward_request(client);
        let first_revision = activity.revision();
        activity.record_forward_request(other);
        assert_ne!(activity.revision(), first_revision);

        activity.record_socks_connection(client);
        activity.record_ca_request(client);

        let snapshot = activity.snapshot();
        assert_eq!(snapshot.forward_requests, 2);
        assert_eq!(snapshot.forward_last.as_deref(), Some("192.168.1.24:60000"));
        assert_eq!(snapshot.socks_connections, 1);
        assert_eq!(snapshot.socks_last.as_deref(), Some("192.168.1.23:51234"));
        assert_eq!(snapshot.ca_requests, 1);
        assert_eq!(snapshot.ca_last.as_deref(), Some("192.168.1.23:51234"));
    }
}
