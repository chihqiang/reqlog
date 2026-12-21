use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::net::TcpListener;

use crate::config::AccessMode;
use crate::config::limits::{BODY_BYTES, MEMORY_BYTES, RECORDS};
use crate::config::listen::{
    CA_HTTP_LISTEN, IP_LISTEN, IP_SOCKS_LISTEN, SYSTEM_LISTEN, SYSTEM_SOCKS_LISTEN,
};
use crate::config::policy::SOCKS_INTERCEPT_PORTS;
use crate::config::policy::{
    OUTBOUND_TLS_VERIFY, PROXY_DIRECTION, ProxyDirection, REVERSE_PRESERVE_HOST, REVERSE_UPSTREAM,
};
use crate::proxy::ProxyActivity;
use crate::proxy::ProxyError;
use crate::proxy::ca_http;
use crate::proxy::forward::{ForwardConfig, start_forward_proxy};
use crate::proxy::reverse::start_reverse_proxy;
use crate::proxy::reverse_http3::{ReverseHttp3Config, start_reverse_http3};
use crate::proxy::socks::{SocksProxyConfig, start_socks_proxy};
use crate::proxy::system_proxy::{self, SystemProxyGuard};
use crate::proxy::upstream::UpstreamProxy;
use crate::session::autosave::AutosaveHandle;
use crate::session::{LiveSession, RuntimeMessages};
use crate::storage::DataDir;
use crate::storage::session::read_session_file;
use crate::tui::app::{App, GuideInfo};

use super::error::TuiError;
use super::event_loop::{run_event_loop, spawn_signal_handler};
use super::guide::build_ip_guide;
use super::replay::{ReplayRoute, ReplayService};
use super::startup::{
    StartedSession, ca_trust_notice, ensure_ca, ensure_initialized, http3_listener_address,
    start_session, validate_mode,
};

/// 以指定接入模式启动 TUI，按需保存会话，并通过可选的 HTTP/SOCKS5 上游代理转发出站连接。
pub fn run(
    data_dir: &DataDir,
    mode: AccessMode,
    save_session: bool,
    upstream: Option<UpstreamProxy>,
) -> Result<(), TuiError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(TuiError::TtyRequired);
    }
    ensure_initialized(data_dir)?;
    validate_mode(mode)?;

    let messages = RuntimeMessages::new();
    if let Some(upstream) = &upstream {
        messages.push(format!("Using upstream proxy {upstream}"));
    }
    if !OUTBOUND_TLS_VERIFY {
        messages.push(
            "Upstream TLS certificate verification is disabled; use this only in a trusted test environment.",
        );
    }
    let prepared_ca = ensure_ca(data_dir)?;
    if prepared_ca.generated {
        messages.push("The CA was generated automatically; clients must explicitly trust it.");
    }
    let ca_trust_notice = ca_trust_notice(data_dir);
    let mut autosave_handle: Option<AutosaveHandle>;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| TuiError::Runtime(error.to_string()))?;

    let listen_addr = match mode {
        AccessMode::System => SYSTEM_LISTEN,
        AccessMode::Ip => IP_LISTEN,
    };
    let listen_label = listen_addr.to_string();
    let http3_addr = http3_listener_address(mode, PROXY_DIRECTION, listen_addr);
    let proxy_listener = runtime
        .block_on(TcpListener::bind(listen_addr))
        .map_err(|source| {
            if source.kind() == io::ErrorKind::AddrInUse {
                TuiError::ListenerInUse(listen_addr)
            } else {
                TuiError::Proxy(ProxyError::Bind {
                    address: listen_addr,
                    source,
                })
            }
        })?;

    let mut ca_listener = None;
    let mut ca_addr = None;
    let mut ca_error = None;
    if mode == AccessMode::Ip {
        let address = CA_HTTP_LISTEN;
        ca_addr = Some(address);
        match runtime.block_on(TcpListener::bind(address)) {
            Ok(listener) => ca_listener = Some(listener),
            Err(error) => ca_error = Some(format!("bind {address}: {error}")),
        }
    }

    let socks_listen_addr = match mode {
        AccessMode::System => Some(SYSTEM_SOCKS_LISTEN),
        AccessMode::Ip if PROXY_DIRECTION == ProxyDirection::Forward => Some(IP_SOCKS_LISTEN),
        AccessMode::Ip => None,
    };
    let socks_binding = if let Some(address) = socks_listen_addr {
        let listener = runtime
            .block_on(TcpListener::bind(address))
            .map_err(|source| {
                if source.kind() == io::ErrorKind::AddrInUse {
                    TuiError::ListenerInUse(address)
                } else {
                    TuiError::Proxy(ProxyError::Bind { address, source })
                }
            })?;
        Some((listener.local_addr().unwrap_or(address), listener))
    } else {
        None
    };
    let socks_addr = socks_binding.as_ref().map(|(address, _)| *address);

    let StartedSession {
        id: session_id,
        handle,
        warning: session_warning,
    } = start_session(data_dir, mode, save_session, &messages);
    autosave_handle = handle;
    let session_notice = Some(if save_session {
        format!("New session: {session_id}")
    } else {
        format!("New session: {session_id} (auto-save off)")
    });
    let sender = autosave_handle.as_ref().map(AutosaveHandle::sender);
    let session = Arc::new(LiveSession::new(
        RECORDS,
        MEMORY_BYTES,
        initial_recording(mode),
        sender,
        messages.clone(),
    ));
    let replay_route = if mode == AccessMode::Ip && PROXY_DIRECTION == ProxyDirection::Reverse {
        let upstream = url::Url::parse(REVERSE_UPSTREAM)
            .map_err(|error| ProxyError::Upstream(error.to_string()))?;
        ReplayRoute::Reverse {
            upstream,
            preserve_host: REVERSE_PRESERVE_HOST,
        }
    } else {
        ReplayRoute::Forward {
            upstream: upstream.clone(),
        }
    };
    let replay = ReplayService::new(
        runtime.handle().clone(),
        Arc::clone(&session),
        replay_route,
        OUTBOUND_TLS_VERIFY,
        BODY_BYTES,
        messages.clone(),
    )?;

    let mut proxy_guard: Option<SystemProxyGuard> = None;
    let guide: Option<GuideInfo>;
    let system_proxy_status;
    let activity = ProxyActivity::default();
    let quit_requested = Arc::new(AtomicBool::new(false));
    spawn_signal_handler(&runtime, &quit_requested, &messages);

    {
        let _runtime_guard = runtime.enter();
        match mode {
            AccessMode::System => {
                start_forward_proxy(
                    proxy_listener,
                    ForwardConfig {
                        session: Arc::clone(&session),
                        body_limit: BODY_BYTES,
                        ca_certificate_pem: prepared_ca.certificate_pem.clone(),
                        ca_private_key_pem: prepared_ca.private_key_pem.clone(),
                        verify_tls: OUTBOUND_TLS_VERIFY,
                        messages: messages.clone(),
                        upstream: upstream.clone(),
                        activity: activity.clone(),
                    },
                )?;
                guide = None;
                let (socks_addr, socks_listener) =
                    socks_binding.expect("system mode binds a SOCKS5 listener");
                start_socks_proxy(SocksProxyConfig {
                    listener: socks_listener,
                    http_proxy: listen_addr,
                    intercept_ports: SOCKS_INTERCEPT_PORTS.to_vec(),
                    messages: messages.clone(),
                    activity: activity.clone(),
                });
                let guard = system_proxy::enable(data_dir, listen_addr, socks_addr, &messages)?;
                system_proxy_status = Some("reqlog".to_owned());
                proxy_guard = Some(guard);
            }
            AccessMode::Ip => {
                match PROXY_DIRECTION {
                    ProxyDirection::Forward => {
                        start_forward_proxy(
                            proxy_listener,
                            ForwardConfig {
                                session: Arc::clone(&session),
                                body_limit: BODY_BYTES,
                                ca_certificate_pem: prepared_ca.certificate_pem.clone(),
                                ca_private_key_pem: prepared_ca.private_key_pem.clone(),
                                verify_tls: OUTBOUND_TLS_VERIFY,
                                messages: messages.clone(),
                                upstream: upstream.clone(),
                                activity: activity.clone(),
                            },
                        )?;
                        let (_, socks_listener) =
                            socks_binding.expect("forward IP mode binds a SOCKS5 listener");
                        start_socks_proxy(SocksProxyConfig {
                            listener: socks_listener,
                            http_proxy: listen_addr,
                            intercept_ports: SOCKS_INTERCEPT_PORTS.to_vec(),
                            messages: messages.clone(),
                            activity: activity.clone(),
                        });
                    }
                    ProxyDirection::Reverse => {
                        start_reverse_proxy(
                            proxy_listener,
                            Arc::clone(&session),
                            REVERSE_UPSTREAM,
                            REVERSE_PRESERVE_HOST,
                            OUTBOUND_TLS_VERIFY,
                            BODY_BYTES,
                            messages.clone(),
                        )?;
                        if let Some(address) = http3_addr {
                            start_reverse_http3(
                                address,
                                ReverseHttp3Config {
                                    session: Arc::clone(&session),
                                    upstream: REVERSE_UPSTREAM.to_owned(),
                                    preserve_host: REVERSE_PRESERVE_HOST,
                                    verify_tls: OUTBOUND_TLS_VERIFY,
                                    body_limit: BODY_BYTES,
                                    ca_certificate_pem: prepared_ca.certificate_pem.clone(),
                                    ca_private_key_pem: prepared_ca.private_key_pem.clone(),
                                    messages: messages.clone(),
                                },
                            )?;
                        }
                    }
                }
                let bound = ca_listener.is_some();
                let guide_info = build_ip_guide(
                    listen_addr,
                    socks_addr,
                    PROXY_DIRECTION,
                    ca_addr.filter(|_| bound),
                    ca_error,
                    http3_addr,
                    prepared_ca.fingerprint_sha256.clone(),
                );
                if let Some(listener) = ca_listener {
                    ca_http::start_ca_http(
                        listener,
                        ca_http::CaHttpConfig {
                            certificate_pem: prepared_ca.certificate_pem.as_bytes().to_vec(),
                            fingerprint_sha256: prepared_ca.fingerprint_sha256.clone(),
                            direction: PROXY_DIRECTION,
                            http_port: listen_addr.port(),
                            socks_port: socks_addr.map(|address| address.port()),
                            activity: activity.clone(),
                            messages: messages.clone(),
                        },
                    );
                }
                guide = Some(guide_info);
                system_proxy_status = None;
            }
        }
    }
    if let Some(notice) = ca_trust_notice {
        messages.push(notice);
    }
    if let Some(notice) = session_notice {
        messages.push(notice);
    }
    if let Some(warning) = session_warning {
        messages.push(warning);
    }

    let mut app = App::new(
        mode,
        listen_label,
        session,
        messages.clone(),
        guide,
        system_proxy_status,
    )
    .with_replay(replay)
    .with_activity(activity);

    let mut cleanup_errors = run_terminal_session(&mut app, &quit_requested);

    if let Some(mut guard) = proxy_guard.take()
        && let Err(error) = guard.restore()
    {
        cleanup_errors.push(error.to_string());
    }

    drop(runtime);
    if let Some(handle) = autosave_handle.take() {
        handle.shutdown();
    }

    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(TuiError::Cleanup(cleanup_errors.join("\n")))
    }
}

/// 从保存的 JSONL 会话文件离线加载记录并启动 TUI，不启动代理、系统代理或自动保存。
pub fn run_loaded(path: &Path) -> Result<(), TuiError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(TuiError::TtyRequired);
    }
    let loaded = read_session_file(path).map_err(|error| TuiError::Session(error.to_string()))?;
    if !loaded.file_exists {
        return Err(TuiError::Session(format!(
            "session file not found: {}",
            path.display()
        )));
    }
    let (mode, records) = loaded.value;
    let messages = RuntimeMessages::new();
    messages.push(format!(
        "Loaded {} records from {}",
        records.len(),
        path.display()
    ));
    for warning in loaded.warnings {
        messages.push(warning);
    }
    let session = Arc::new(LiveSession::from_records(
        records,
        RECORDS,
        MEMORY_BYTES,
        None,
        messages.clone(),
    ));
    let listen_label = format!(
        "offline:{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    );
    let mut app = App::new(mode, listen_label, session, messages, None, None);
    let quit = AtomicBool::new(false);
    let cleanup_errors = run_terminal_session(&mut app, &quit);
    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(TuiError::Cleanup(cleanup_errors.join("\n")))
    }
}

/// 初始化终端、启用 bracketed paste 并运行事件循环，返回清理阶段收集到的错误。
fn run_terminal_session(app: &mut App, quit: &AtomicBool) -> Vec<String> {
    let mut cleanup_errors = Vec::new();
    let mut terminal = match ratatui::try_init() {
        Ok(mut terminal) => {
            if let Err(error) = terminal.hide_cursor() {
                cleanup_errors.push(format!("Failed to hide the cursor: {error}"));
            }
            if let Err(error) =
                crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)
            {
                cleanup_errors.push(format!("Failed to enable bracketed paste: {error}"));
            }
            Some(terminal)
        }
        Err(error) => {
            cleanup_errors.push(format!("Failed to initialize the terminal: {error}"));
            if let Err(restore_error) = ratatui::try_restore() {
                cleanup_errors.push(format!(
                    "Failed to restore the terminal after initialization failure: {restore_error}"
                ));
            }
            None
        }
    };
    let terminal_initialized = terminal.is_some();
    if let Some(terminal) = terminal.as_mut() {
        if let Err(error) = run_event_loop(terminal, app, quit) {
            cleanup_errors.push(error.to_string());
        }
        if let Err(error) =
            crossterm::execute!(io::stdout(), crossterm::event::DisableBracketedPaste)
        {
            cleanup_errors.push(format!("Failed to disable bracketed paste: {error}"));
        }
        let _ = terminal.show_cursor();
    }
    drop(terminal);
    if terminal_initialized && let Err(error) = ratatui::try_restore() {
        cleanup_errors.push(format!("Failed to restore the terminal: {error}"));
    }
    cleanup_errors
}

/// IP 模式在代理配置完成后立即开始录制；系统模式启动时处于暂停状态。
fn initial_recording(mode: AccessMode) -> bool {
    mode == AccessMode::Ip
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::SocketAddr;

    use crate::cmd::init;
    use crate::config::ProxyDirection;
    use crate::config::listen::{CA_HTTP_PORT, HTTP_PORT, SOCKS_PORT};
    use crate::session::RuntimeMessages;
    use crate::storage::DataDir;
    use crate::storage::session::session_file;
    use crate::tui::error::TuiError;
    use crate::tui::guide::build_ip_guide;
    use crate::tui::startup::{StartedSession, ensure_ca, http3_listener_address, start_session};

    use crate::record::{ConnectionType, Direction, Record, RecordState, RequestData, Timing};
    use crate::storage::session::compact_session;

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    fn record(state: RecordState) -> Record {
        Record {
            id: "record".to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/path".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn ip_guide_contains_the_ca_url_qr_and_safety_warnings() {
        let fingerprint = "ab".repeat(32);
        let guide = build_ip_guide(
            loopback(HTTP_PORT),
            Some(loopback(SOCKS_PORT)),
            ProxyDirection::Forward,
            Some(loopback(CA_HTTP_PORT)),
            None,
            None,
            fingerprint.clone(),
        );

        assert_eq!(guide.proxy_label, format!("127.0.0.1:{HTTP_PORT}"));
        assert_eq!(guide.proxy_url, format!("http://127.0.0.1:{HTTP_PORT}"));
        assert_eq!(
            guide.proxy_env_command.as_deref(),
            Some(
                format!(
                    "export HTTP_PROXY=http://127.0.0.1:{HTTP_PORT}\nexport HTTPS_PROXY=http://127.0.0.1:{HTTP_PORT}"
                )
                .as_str()
            )
        );
        assert_eq!(guide.ca_fingerprint_sha256, fingerprint);
        assert_eq!(
            guide.socks_label.as_deref(),
            Some(format!("127.0.0.1:{SOCKS_PORT}").as_str())
        );
        assert_eq!(
            guide.ca_url.as_deref(),
            Some(format!("http://127.0.0.1:{CA_HTTP_PORT}/").as_str())
        );
        assert!(!guide.qr_proxy_lines.is_empty());
        assert!(!guide.qr_ca_lines.is_empty());
        assert!(
            guide
                .warnings
                .iter()
                .any(|warning| warning.contains("only from this machine"))
        );
        assert!(
            guide
                .warnings
                .iter()
                .any(|warning| warning.contains("no authentication"))
        );
        assert!(
            guide
                .warnings
                .iter()
                .any(|warning| warning.contains("not captured"))
        );
        assert!(
            guide
                .warnings
                .iter()
                .any(|warning| warning.contains("cannot configure SOCKS5"))
        );
        assert_eq!(
            guide.addresses,
            vec![crate::tui::app::GuideAddress {
                interface: "loopback".to_owned(),
                ip: "127.0.0.1".parse().unwrap(),
            }]
        );
    }

    #[test]
    fn ip_guide_shows_the_http3_endpoint_when_enabled() {
        let guide = build_ip_guide(
            loopback(HTTP_PORT),
            None,
            ProxyDirection::Reverse,
            Some(loopback(CA_HTTP_PORT)),
            None,
            Some(loopback(HTTP_PORT)),
            "00".repeat(32),
        );

        assert_eq!(
            guide.http3_url.as_deref(),
            Some(format!("https://127.0.0.1:{HTTP_PORT}/").as_str())
        );
        assert_eq!(guide.proxy_url, format!("http://127.0.0.1:{HTTP_PORT}/"));
        assert!(guide.proxy_env_command.is_none());
        assert!(!guide.qr_proxy_lines.is_empty());
        assert!(guide.socks_label.is_none());
        assert!(
            guide
                .warnings
                .iter()
                .any(|warning| warning.contains("HTTP/3 reverse-proxy address"))
        );
    }

    #[test]
    fn ip_guide_reports_a_ca_service_bind_failure() {
        let guide = build_ip_guide(
            loopback(HTTP_PORT),
            Some(loopback(SOCKS_PORT)),
            ProxyDirection::Forward,
            None,
            Some("address already in use".to_owned()),
            None,
            "00".repeat(32),
        );

        assert!(guide.ca_url.is_none());
        assert!(guide.qr_ca_lines.is_empty());
        assert!(!guide.qr_proxy_lines.is_empty());
        assert_eq!(guide.ca_error.as_deref(), Some("address already in use"));
    }

    #[test]
    fn missing_ca_files_are_generated_at_tui_startup() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        std::fs::remove_file(data_dir.ca_certificate()).unwrap();
        std::fs::remove_file(data_dir.ca_private_key()).unwrap();

        let prepared = ensure_ca(&data_dir).unwrap();

        assert!(prepared.generated);
        assert!(prepared.certificate_pem.contains("BEGIN CERTIFICATE"));
        assert!(data_dir.ca_certificate().is_file());
        assert!(data_dir.ca_private_key().is_file());
    }

    #[test]
    fn partially_missing_ca_files_are_not_silently_replaced() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        std::fs::remove_file(data_dir.ca_private_key()).unwrap();

        let error = ensure_ca(&data_dir).unwrap_err();

        assert!(matches!(error, TuiError::Ca(_)));
        assert!(data_dir.ca_certificate().is_file());
        assert!(!data_dir.ca_private_key().exists());
    }

    #[test]
    fn startup_creates_a_new_session_file_and_ignores_history() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        data_dir.ensure_sessions_dir().unwrap();
        compact_session(&data_dir, AccessMode::Ip, &[record(RecordState::Completed)]).unwrap();
        let messages = RuntimeMessages::new();

        let StartedSession {
            id,
            handle,
            warning,
        } = start_session(&data_dir, AccessMode::Ip, true, &messages);

        assert!(warning.is_none());
        let handle = handle.unwrap();
        let path = session_file(&data_dir, &id);
        assert!(path.is_file());
        assert!(data_dir.sessions_dir().is_dir());
        assert_eq!(
            session_file(&data_dir, &id),
            data_dir.sessions_dir().join(format!("{id}.jsonl"))
        );
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 1);
        assert!(!content.contains("\"type\":\"record\""));
        handle.shutdown();
    }

    #[test]
    fn each_start_generates_a_new_session_id() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        let messages = RuntimeMessages::new();

        let StartedSession {
            id: first,
            handle: first_handle,
            warning: first_warning,
        } = start_session(&data_dir, AccessMode::Ip, true, &messages);
        first_handle.unwrap().shutdown();
        let StartedSession {
            id: second,
            handle: second_handle,
            warning: second_warning,
        } = start_session(&data_dir, AccessMode::Ip, true, &messages);
        second_handle.unwrap().shutdown();

        assert!(first_warning.is_none());
        assert!(second_warning.is_none());
        assert_ne!(first, second);
        assert!(session_file(&data_dir, &first).is_file());
        assert!(session_file(&data_dir, &second).is_file());
        assert!(!data_dir.state_dir().join("current-session-ip.txt").exists());
    }

    #[test]
    fn autosave_off_creates_no_session_file() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        init::initialize(&data_dir, false).unwrap();
        let messages = RuntimeMessages::new();

        let StartedSession {
            id,
            handle,
            warning,
        } = start_session(&data_dir, AccessMode::Ip, false, &messages);

        assert!(handle.is_none());
        assert!(warning.is_none());
        assert!(!session_file(&data_dir, &id).exists());
        assert!(!data_dir.sessions_dir().exists());
        assert!(!data_dir.state_dir().join("current-session-ip.txt").exists());
    }

    #[test]
    fn http3_listener_is_automatic_only_for_ip_reverse_mode() {
        let address = loopback(HTTP_PORT);

        assert_eq!(
            http3_listener_address(AccessMode::Ip, ProxyDirection::Forward, address),
            None
        );
        assert_eq!(
            http3_listener_address(AccessMode::System, ProxyDirection::Forward, address),
            None
        );

        assert_eq!(
            http3_listener_address(AccessMode::Ip, ProxyDirection::Reverse, address),
            Some(address)
        );
        assert_eq!(
            http3_listener_address(AccessMode::System, ProxyDirection::Reverse, address),
            None
        );
    }

    #[test]
    fn ip_mode_starts_recording_while_system_mode_starts_paused() {
        assert!(initial_recording(AccessMode::Ip));
        assert!(!initial_recording(AccessMode::System));
    }
}
