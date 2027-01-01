use std::fs;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::net::TcpListener;

use crate::ca;
use crate::ca::trust::{self, TrustState};
use crate::cmd::init;
use crate::defs::limits::{BODY_BYTES, MEMORY_BYTES, RECORDS};
use crate::defs::listen::{
    CA_HTTP_LISTEN, IP_LISTEN, IP_SOCKS_LISTEN, SYSTEM_LISTEN, SYSTEM_SOCKS_LISTEN,
};
use crate::defs::policy::{
    OUTBOUND_TLS_VERIFY, REVERSE_PRESERVE_HOST, REVERSE_UPSTREAM, SOCKS_INTERCEPT_PORTS,
};
use crate::defs::{AccessMode, PROXY_DIRECTION, ProxyDirection};
use crate::proxy::ProxyActivity;
use crate::proxy::ProxyError;
use crate::proxy::ca_http;
use crate::proxy::forward::{ForwardConfig, start_forward_proxy};
use crate::proxy::passthrough::{PassthroughConfig, start_passthrough_proxy};
use crate::proxy::reverse::start_reverse_proxy;
use crate::proxy::reverse_http3::{ReverseHttp3Config, start_reverse_http3};
use crate::proxy::socks::{SocksProxyConfig, start_socks_proxy};
use crate::proxy::system_proxy::{self, SystemProxyGuard};
use crate::proxy::upstream::UpstreamProxy;
use crate::session::autosave::AutosaveHandle;
use crate::session::{LiveSession, RuntimeMessages};
use crate::storage::DataDir;
use crate::storage::session::{compact_session_file, new_session_id, session_file};
use crate::tui::app::GuideInfo;

use super::error::TuiError;
use super::event_loop::spawn_signal_handler;
use super::guide::build_ip_guide;

#[derive(Debug)]
pub(crate) struct PreparedCa {
    pub(crate) certificate_pem: String,
    pub(crate) private_key_pem: String,
    pub(crate) fingerprint_sha256: String,
    pub(crate) generated: bool,
}

/// 确认当前数据目录已经初始化。
pub(crate) fn ensure_initialized(data_dir: &DataDir) -> Result<(), TuiError> {
    if data_dir.root().is_dir() {
        Ok(())
    } else {
        Err(TuiError::NotInitialized)
    }
}

/// 校验访问模式：系统模式不支持反向代理，并且当前仅在 macOS 上可用。
pub(crate) fn validate_mode(mode: AccessMode) -> Result<(), TuiError> {
    if mode != AccessMode::System {
        return Ok(());
    }
    if PROXY_DIRECTION == ProxyDirection::Reverse {
        return Err(TuiError::SystemModeUnavailable(
            "reverse direction is not supported in system mode".to_owned(),
        ));
    }
    if !cfg!(target_os = "macos") {
        return Err(TuiError::SystemModeUnavailable(
            "system mode is only supported on macOS".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn http3_listener_address(
    mode: AccessMode,
    direction: ProxyDirection,
    listen_addr: SocketAddr,
) -> Option<SocketAddr> {
    (mode == AccessMode::Ip && direction == ProxyDirection::Reverse).then_some(listen_addr)
}

/// 启动代理运行时所需的选项。
#[derive(Debug)]
pub(crate) struct StartOptions {
    /// 本次运行的访问模式。
    pub(crate) mode: AccessMode,
    /// 是否将本次会话保存到 JSONL 会话文件。
    pub(crate) save_session: bool,
    /// 手动指定的 HTTP 或 SOCKS5 上游代理。
    pub(crate) upstream: Option<UpstreamProxy>,
    /// 会话是否在启动后立即开始录制。
    pub(crate) recording: bool,
    /// 是否启用 HTTPS 解密（需要 CA）；关闭时 CONNECT 流量按隧道直通转发且不依赖 CA。
    pub(crate) decrypt: bool,
    /// 是否把新会话提示写入运行时消息。
    pub(crate) announce_session: bool,
}

/// 已启动的代理运行时，由 TUI 与无界面命令共享。
pub(crate) struct RunningProxy {
    /// 代理绑定的监听地址。
    pub(crate) listen_addr: SocketAddr,
    /// 实际绑定的 SOCKS5 监听地址。
    pub(crate) socks_addr: Option<SocketAddr>,
    /// IP 模式生成的接入引导；系统模式为 `None`。
    pub(crate) guide: Option<GuideInfo>,
    /// 系统模式启用系统代理后的状态标签。
    pub(crate) system_proxy_status: Option<String>,
    /// 在 drop 或显式恢复时还原系统代理的守卫。
    pub(crate) proxy_guard: Option<SystemProxyGuard>,
    /// 客户端连通性统计。
    pub(crate) activity: ProxyActivity,
    /// 接收本次捕获记录的实时会话。
    pub(crate) session: Arc<LiveSession>,
    /// 运行时诊断消息。
    pub(crate) messages: RuntimeMessages,
    /// 启用会话保存时的后台自动保存句柄。
    pub(crate) autosave_handle: Option<AutosaveHandle>,
    /// 收到 SIGINT/SIGTERM 后置位的退出标志。
    pub(crate) quit: Arc<AtomicBool>,
}

/// 创建多线程 Tokio 运行时，并启用全部驱动。
pub(crate) fn create_runtime() -> Result<tokio::runtime::Runtime, TuiError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| TuiError::Runtime(error.to_string()))
}

/// 在 `address` 上绑定 TCP 监听器，并把端口占用转换为专用错误。
fn bind_listener(
    runtime: &tokio::runtime::Runtime,
    address: SocketAddr,
) -> Result<TcpListener, TuiError> {
    runtime
        .block_on(TcpListener::bind(address))
        .map_err(|source| {
            if source.kind() == io::ErrorKind::AddrInUse {
                TuiError::ListenerInUse(address)
            } else {
                TuiError::Proxy(ProxyError::Bind { address, source })
            }
        })
}

/// 初始化数据目录与 CA，绑定所需监听器并启动代理、SOCKS5、CA 下载服务和系统代理。
pub(crate) fn start_proxy(
    runtime: &tokio::runtime::Runtime,
    data_dir: &DataDir,
    options: StartOptions,
) -> Result<RunningProxy, TuiError> {
    let StartOptions {
        mode,
        save_session,
        upstream,
        recording,
        decrypt,
        announce_session,
    } = options;
    if !decrypt {
        data_dir.ensure_layout().map_err(|error| {
            TuiError::Io(io::Error::other(format!(
                "failed to prepare data directory {}: {error}",
                data_dir.root().display()
            )))
        })?;
    } else {
        ensure_initialized(data_dir)?;
    }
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
    let prepared_ca = if !decrypt {
        None
    } else {
        let prepared_ca = ensure_ca(data_dir)?;
        if prepared_ca.generated {
            messages.push("The CA was generated automatically; clients must explicitly trust it.");
        }
        Some(prepared_ca)
    };
    let ca_trust_notice = if !decrypt {
        None
    } else {
        ca_trust_notice(data_dir)
    };

    let listen_addr = match mode {
        AccessMode::System => SYSTEM_LISTEN,
        AccessMode::Ip => IP_LISTEN,
    };
    let http3_addr = http3_listener_address(mode, PROXY_DIRECTION, listen_addr);
    let proxy_listener = bind_listener(runtime, listen_addr)?;

    let mut ca_listener = None;
    let mut ca_addr = None;
    let mut ca_error = None;
    if mode == AccessMode::Ip && decrypt {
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
        let listener = bind_listener(runtime, address)?;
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
    let autosave_handle = handle;
    let session_notice = announce_session.then(|| {
        if save_session {
            format!("New session: {session_id}")
        } else {
            format!("New session: {session_id} (auto-save off)")
        }
    });
    let sender = autosave_handle.as_ref().map(AutosaveHandle::sender);
    let session = Arc::new(LiveSession::new(
        RECORDS,
        MEMORY_BYTES,
        recording,
        sender,
        messages.clone(),
    ));

    let mut proxy_guard: Option<SystemProxyGuard> = None;
    let guide: Option<GuideInfo>;
    let system_proxy_status;
    let activity = ProxyActivity::default();
    let quit_requested = Arc::new(AtomicBool::new(false));
    spawn_signal_handler(runtime, &quit_requested, &messages);

    {
        let _runtime_guard = runtime.enter();
        match mode {
            AccessMode::System => {
                if !decrypt {
                    start_passthrough_proxy(
                        proxy_listener,
                        PassthroughConfig {
                            session: Arc::clone(&session),
                            body_limit: BODY_BYTES,
                            verify_tls: OUTBOUND_TLS_VERIFY,
                            upstream: upstream.clone(),
                            messages: messages.clone(),
                            activity: activity.clone(),
                        },
                    )?;
                } else {
                    let ca = prepared_ca.as_ref().ok_or_else(|| {
                        TuiError::Ca("CA is required when HTTPS decryption is enabled".to_owned())
                    })?;
                    start_forward_proxy(
                        proxy_listener,
                        ForwardConfig {
                            session: Arc::clone(&session),
                            body_limit: BODY_BYTES,
                            ca_certificate_pem: ca.certificate_pem.clone(),
                            ca_private_key_pem: ca.private_key_pem.clone(),
                            verify_tls: OUTBOUND_TLS_VERIFY,
                            messages: messages.clone(),
                            upstream: upstream.clone(),
                            activity: activity.clone(),
                        },
                    )?;
                }
                guide = None;
                let (socks_addr, socks_listener) =
                    socks_binding.expect("system mode binds a SOCKS5 listener");
                start_socks_proxy(SocksProxyConfig {
                    listener: socks_listener,
                    http_proxy: listen_addr,
                    intercept_ports: SOCKS_INTERCEPT_PORTS.to_vec(),
                    bridge_all: !decrypt,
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
                        if !decrypt {
                            start_passthrough_proxy(
                                proxy_listener,
                                PassthroughConfig {
                                    session: Arc::clone(&session),
                                    body_limit: BODY_BYTES,
                                    verify_tls: OUTBOUND_TLS_VERIFY,
                                    upstream: upstream.clone(),
                                    messages: messages.clone(),
                                    activity: activity.clone(),
                                },
                            )?;
                        } else {
                            let ca = prepared_ca.as_ref().ok_or_else(|| {
                                TuiError::Ca(
                                    "CA is required when HTTPS decryption is enabled".to_owned(),
                                )
                            })?;
                            start_forward_proxy(
                                proxy_listener,
                                ForwardConfig {
                                    session: Arc::clone(&session),
                                    body_limit: BODY_BYTES,
                                    ca_certificate_pem: ca.certificate_pem.clone(),
                                    ca_private_key_pem: ca.private_key_pem.clone(),
                                    verify_tls: OUTBOUND_TLS_VERIFY,
                                    messages: messages.clone(),
                                    upstream: upstream.clone(),
                                    activity: activity.clone(),
                                },
                            )?;
                        }
                        let (_, socks_listener) =
                            socks_binding.expect("forward IP mode binds a SOCKS5 listener");
                        start_socks_proxy(SocksProxyConfig {
                            listener: socks_listener,
                            http_proxy: listen_addr,
                            intercept_ports: SOCKS_INTERCEPT_PORTS.to_vec(),
                            bridge_all: !decrypt,
                            messages: messages.clone(),
                            activity: activity.clone(),
                        });
                    }
                    ProxyDirection::Reverse => {
                        let ca = prepared_ca.as_ref().ok_or_else(|| {
                            TuiError::Ca("CA is required for the reverse proxy".to_owned())
                        })?;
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
                                    ca_certificate_pem: ca.certificate_pem.clone(),
                                    ca_private_key_pem: ca.private_key_pem.clone(),
                                    messages: messages.clone(),
                                },
                            )?;
                        }
                    }
                }
                let bound = ca_listener.is_some();
                let ca_fingerprint_sha256 = prepared_ca
                    .as_ref()
                    .map(|ca| ca.fingerprint_sha256.clone())
                    .unwrap_or_default();
                let guide_info = build_ip_guide(
                    listen_addr,
                    socks_addr,
                    PROXY_DIRECTION,
                    ca_addr.filter(|_| bound),
                    ca_error,
                    http3_addr,
                    ca_fingerprint_sha256,
                );
                if let Some(listener) = ca_listener {
                    let ca = prepared_ca.as_ref().ok_or_else(|| {
                        TuiError::Ca("CA is required for the CA download service".to_owned())
                    })?;
                    ca_http::start_ca_http(
                        listener,
                        ca_http::CaHttpConfig {
                            certificate_pem: ca.certificate_pem.as_bytes().to_vec(),
                            fingerprint_sha256: ca.fingerprint_sha256.clone(),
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

    Ok(RunningProxy {
        listen_addr,
        socks_addr,
        guide,
        system_proxy_status,
        proxy_guard,
        activity,
        session,
        messages,
        autosave_handle,
        quit: quit_requested,
    })
}

/// 确保 CA 证书和私钥存在：两者都缺失时初始化，仅缺其一时报错，并校验证书指纹与私钥格式。
pub(crate) fn ensure_ca(data_dir: &DataDir) -> Result<PreparedCa, TuiError> {
    let certificate_path = data_dir.ca_certificate();
    let private_key_path = data_dir.ca_private_key();
    let certificate_exists = certificate_path.exists();
    let private_key_exists = private_key_path.exists();
    let generated = if !certificate_exists && !private_key_exists {
        init::initialize(data_dir, false)?;
        true
    } else if certificate_exists != private_key_exists {
        return Err(TuiError::Ca(
            "CA files are incomplete; run `reqlog init --renew-ca`".to_owned(),
        ));
    } else {
        false
    };

    let fingerprint_sha256 = ca::certificate_fingerprint_sha256(&certificate_path)
        .map_err(|error| TuiError::Ca(error.to_string()))?;
    let certificate_pem = fs::read_to_string(&certificate_path)
        .map_err(|error| TuiError::Ca(format!("failed to read CA certificate: {error}")))?;
    let private_key_pem = fs::read_to_string(&private_key_path)
        .map_err(|error| TuiError::Ca(format!("failed to read CA private key: {error}")))?;
    rcgen::KeyPair::from_pem(&private_key_pem)
        .map_err(|error| TuiError::Ca(format!("invalid CA private key: {error}")))?;

    Ok(PreparedCa {
        certificate_pem,
        private_key_pem,
        fingerprint_sha256,
        generated,
    })
}

pub(crate) struct StartedSession {
    pub(crate) id: String,
    pub(crate) handle: Option<AutosaveHandle>,
    pub(crate) warning: Option<String>,
}

/// 为新会话生成 ID，并按 `save_session` 创建自动保存文件与后台写入任务；失败时降级为禁用自动保存并返回警告。
pub(crate) fn start_session(
    data_dir: &DataDir,
    mode: AccessMode,
    save_session: bool,
    messages: &RuntimeMessages,
) -> StartedSession {
    let id = new_session_id();
    if !save_session {
        return StartedSession {
            id,
            handle: None,
            warning: None,
        };
    }
    if let Err(error) = data_dir.ensure_sessions_dir() {
        return StartedSession {
            id,
            handle: None,
            warning: Some(format!(
                "Auto-save is disabled; the sessions directory could not be created: {error}"
            )),
        };
    }

    let mut warnings = Vec::new();
    let path = session_file(data_dir, &id);
    let mut handle = None;
    if let Err(error) = compact_session_file(&path, mode, &[]) {
        warnings.push(format!(
            "Auto-save is disabled; the new session file could not be created: {error}"
        ));
    } else {
        match AutosaveHandle::start(path, mode, messages.clone()) {
            Ok(started) => handle = Some(started),
            Err(error) => {
                warnings.push(format!("Auto-save writer could not start: {error}"));
            }
        }
    }

    StartedSession {
        id,
        handle,
        warning: if warnings.is_empty() {
            None
        } else {
            Some(warnings.join(" "))
        },
    }
}

/// 检查当前 CA 的系统信任状态并生成提示；信任状态未知或检查失败时也会返回提示。
pub(crate) fn ca_trust_notice(data_dir: &DataDir) -> Option<String> {
    match trust::status(data_dir) {
        Ok(report) => {
            let mut notices = Vec::new();
            match report.state {
                TrustState::Trusted => {}
                TrustState::NotTrusted => notices.push(format!(
                    "The current CA is not trusted by the system; run `reqlog init` to install it, or import {} manually.",
                    report.certificate_path.display()
                )),
                TrustState::Unknown => notices.push(format!(
                    "The current CA trust state is unknown; run `reqlog init` to install it, or import {} if needed.",
                    report.certificate_path.display()
                )),
            }
            if let Some(warning) = report.warning {
                notices.push(warning);
            }
            if notices.is_empty() {
                None
            } else {
                Some(notices.join(" "))
            }
        }
        Err(error) => Some(format!("Could not check CA trust: {error}")),
    }
}
