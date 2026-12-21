use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::paths::STATE_FILE;
use crate::session::RuntimeMessages;
use crate::storage::DataDir;
use crate::storage::fsutil;

const NETWORKSETUP: &str = "/usr/sbin/networksetup";
const ROUTE: &str = "/sbin/route";
const SUDO: &str = "/usr/bin/sudo";
const ID: &str = "/usr/bin/id";
const STATE_VERSION: u32 = 2;

/// 已保存的手动 HTTP、HTTPS 或 SOCKS 代理设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NetworkProxy {
    enabled: bool,
    server: String,
    port: u16,
}

/// reqlog 修改系统代理前持久化的恢复状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedProxyState {
    version: u32,
    service: String,
    http: NetworkProxy,
    https: NetworkProxy,
    #[serde(default)]
    socks: Option<NetworkProxy>,
    managed_host: String,
    managed_port: u16,
}

/// 系统代理设置或恢复过程中出现的错误。
#[derive(Debug, Error)]
pub enum SystemProxyError {
    /// 系统代理模式仅在 macOS 上可用。
    #[error("System proxy mode is only supported on macOS; use `--mode ip`")]
    Unsupported,
    /// 无法识别当前活跃的网络服务。
    #[error("Failed to identify the active macOS network service")]
    NetworkService,
    /// networksetup 读取命令失败。
    #[error("Failed to read system proxy settings: {0}")]
    Read(String),
    /// 无法保存或加载状态文件。
    #[error("Failed to manage system proxy recovery state: {0}")]
    State(String),
    /// 设置系统代理失败。
    #[error("Failed to enable system proxy: {0}")]
    Set(String),
    /// 恢复已保存的代理设置失败。
    #[error(
        "Failed to restore the system proxy: {message}\nCurrent state: {current}\n\nManual recovery:\n{manual}"
    )]
    Restore {
        /// 底层失败详情。
        message: String,
        /// 对剩余代理设置的尽力描述。
        current: String,
        /// 恢复已保存设置的手动命令。
        manual: String,
    },
    /// 启动时无法处理遗留的恢复文件。
    #[error("A previous reqlog system-proxy state could not be recovered: {0}")]
    Recovery(String),
}

/// 在 drop 时按需恢复已保存系统代理设置的守卫。
pub struct SystemProxyGuard {
    state_file: PathBuf,
    saved: SavedProxyState,
    restored: bool,
    restore_attempted: bool,
}

impl SystemProxyGuard {
    /// 返回正在管理的活跃网络服务。
    pub fn service(&self) -> &str {
        &self.saved.service
    }

    /// 恢复已保存的手动 HTTP、HTTPS 和 SOCKS 代理设置。
    pub fn restore(&mut self) -> Result<(), SystemProxyError> {
        self.restore_attempted = true;
        if self.restored {
            return Ok(());
        }
        match restore_saved(&self.saved) {
            Ok(()) => {
                remove_state_file(&self.state_file)?;
                self.restored = true;
                Ok(())
            }
            Err(message) => {
                let current = describe_current(&self.saved.service);
                Err(SystemProxyError::Restore {
                    message,
                    current,
                    manual: manual_recovery(&self.saved),
                })
            }
        }
    }
}

impl Drop for SystemProxyGuard {
    fn drop(&mut self) {
        if self.restored || self.restore_attempted {
            return;
        }
        if let Err(error) = self.restore() {
            eprintln!("error: {error}");
        }
    }
}

/// 保存当前代理设置，并将 HTTP/HTTPS 代理指向 `listen`、SOCKS 代理指向 `socks_listen`。
pub fn enable(
    data_dir: &DataDir,
    listen: SocketAddr,
    socks_listen: SocketAddr,
    messages: &RuntimeMessages,
) -> Result<SystemProxyGuard, SystemProxyError> {
    if !cfg!(target_os = "macos") {
        return Err(SystemProxyError::Unsupported);
    }
    let service = active_service().map_err(|error| {
        SystemProxyError::Read(format!("unable to determine network service: {error}"))
    })?;
    let state_file = data_dir.state_dir().join(STATE_FILE);

    if state_file.exists() {
        let saved = read_state(&state_file)?;
        restore_saved(&saved).map_err(|message| {
            let current = describe_current(&saved.service);
            SystemProxyError::Restore {
                message: format!("leftover state from a previous run: {message}"),
                current,
                manual: manual_recovery(&saved),
            }
        })?;
        remove_state_file(&state_file).map_err(|error| {
            SystemProxyError::Recovery(format!(
                "restored a previous proxy state but could not remove {}: {error}",
                state_file.display()
            ))
        })?;
        messages.push("Restored the system proxy settings left by a previous reqlog run.");
    }

    let http =
        read_proxy(&service, false).map_err(|error| SystemProxyError::Read(error.to_string()))?;
    let https =
        read_proxy(&service, true).map_err(|error| SystemProxyError::Read(error.to_string()))?;
    let socks =
        read_socks_proxy(&service).map_err(|error| SystemProxyError::Read(error.to_string()))?;
    warn_unmanaged_proxies(&service, messages);

    let managed_host = proxy_host(listen);
    let managed_socks_host = proxy_host(socks_listen);
    let managed_port = listen.port();
    let managed_socks_port = socks_listen.port();
    let saved = SavedProxyState {
        version: STATE_VERSION,
        service,
        http,
        https,
        socks: Some(socks),
        managed_host: managed_host.clone(),
        managed_port,
    };
    write_state(&state_file, &saved)?;

    let commands = [
        vec![
            "-setwebproxy".to_owned(),
            saved.service.clone(),
            managed_host.clone(),
            managed_port.to_string(),
        ],
        vec![
            "-setwebproxystate".to_owned(),
            saved.service.clone(),
            "on".to_owned(),
        ],
        vec![
            "-setsecurewebproxy".to_owned(),
            saved.service.clone(),
            managed_host,
            managed_port.to_string(),
        ],
        vec![
            "-setsecurewebproxystate".to_owned(),
            saved.service.clone(),
            "on".to_owned(),
        ],
        vec![
            "-setsocksfirewallproxy".to_owned(),
            saved.service.clone(),
            managed_socks_host,
            managed_socks_port.to_string(),
        ],
        vec![
            "-setsocksfirewallproxystate".to_owned(),
            saved.service.clone(),
            "on".to_owned(),
        ],
    ];

    let mut changed = false;
    let mut failure = None;
    for command in commands {
        match run_privileged(&command) {
            Ok(()) => changed = true,
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }

    if let Some(failure) = failure {
        if changed {
            if restore_saved(&saved).is_ok() && remove_state_file(&state_file).is_ok() {
                return Err(SystemProxyError::Set(format!(
                    "{failure}; the previous proxy settings were restored"
                )));
            }
            let current = describe_current(&saved.service);
            return Err(SystemProxyError::Restore {
                message: format!("{failure}; automatic rollback also failed"),
                current,
                manual: manual_recovery(&saved),
            });
        }
        let _ = remove_state_file(&state_file);
        return Err(SystemProxyError::Set(failure));
    }

    Ok(SystemProxyGuard {
        state_file,
        saved,
        restored: false,
        restore_attempted: false,
    })
}

fn proxy_host(listen: SocketAddr) -> String {
    let ip = listen.ip();
    if ip.is_unspecified() {
        if listen.is_ipv6() {
            "::1".to_owned()
        } else {
            "127.0.0.1".to_owned()
        }
    } else {
        ip.to_string()
    }
}

/// 读取并校验持久化的系统代理恢复状态，版本不匹配时返回错误。
fn read_state(path: &Path) -> Result<SavedProxyState, SystemProxyError> {
    let bytes = fs::read(path)
        .map_err(|error| SystemProxyError::State(format!("{}: {error}", path.display())))?;
    let state: SavedProxyState = serde_json::from_slice(&bytes)
        .map_err(|error| SystemProxyError::State(format!("{}: {error}", path.display())))?;
    if !(1..=STATE_VERSION).contains(&state.version) {
        return Err(SystemProxyError::State(format!(
            "{} uses unsupported recovery version {}",
            path.display(),
            state.version
        )));
    }
    Ok(state)
}

fn write_state(path: &Path, state: &SavedProxyState) -> Result<(), SystemProxyError> {
    let bytes =
        serde_json::to_vec(state).map_err(|error| SystemProxyError::State(error.to_string()))?;
    fsutil::write_private_atomic(path, &bytes)
        .map_err(|error| SystemProxyError::State(format!("{}: {error}", path.display())))
}

fn remove_state_file(path: &Path) -> Result<(), SystemProxyError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SystemProxyError::State(format!(
            "{}: {error}",
            path.display()
        ))),
    }
}

fn restore_saved(saved: &SavedProxyState) -> Result<(), String> {
    restore_proxy(&saved.service, false, &saved.http)?;
    restore_proxy(&saved.service, true, &saved.https)?;
    if let Some(socks) = &saved.socks {
        restore_socks_proxy(&saved.service, socks)?;
    }
    Ok(())
}

/// 恢复指定网络服务上已保存的 HTTP 或 HTTPS 手动代理设置及其启用状态。
fn restore_proxy(service: &str, secure: bool, proxy: &NetworkProxy) -> Result<(), String> {
    let (set_command, state_command) = if secure {
        ("-setsecurewebproxy", "-setsecurewebproxystate")
    } else {
        ("-setwebproxy", "-setwebproxystate")
    };
    if !proxy.server.is_empty() && proxy.port != 0 {
        run_privileged(&[
            set_command.to_owned(),
            service.to_owned(),
            proxy.server.clone(),
            proxy.port.to_string(),
        ])?;
    }
    run_privileged(&[
        state_command.to_owned(),
        service.to_owned(),
        if proxy.enabled { "on" } else { "off" }.to_owned(),
    ])
}

/// 恢复指定网络服务上已保存的 SOCKS 手动代理设置及其启用状态。
fn restore_socks_proxy(service: &str, proxy: &NetworkProxy) -> Result<(), String> {
    if !proxy.server.is_empty() && proxy.port != 0 {
        run_privileged(&[
            "-setsocksfirewallproxy".to_owned(),
            service.to_owned(),
            proxy.server.clone(),
            proxy.port.to_string(),
        ])?;
    }
    run_privileged(&[
        "-setsocksfirewallproxystate".to_owned(),
        service.to_owned(),
        if proxy.enabled { "on" } else { "off" }.to_owned(),
    ])
}

/// 以管理员权限执行 networksetup 命令：已是 root 时直接执行，否则通过 sudo。
fn run_privileged(args: &[String]) -> Result<(), String> {
    let mut command = if is_root() {
        Command::new(NETWORKSETUP)
    } else {
        let mut command = Command::new(SUDO);
        command.arg(NETWORKSETUP);
        command
    };
    command.args(args);
    let status = command
        .status()
        .map_err(|error| format!("failed to run administrator command: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("administrator command exited with {status}"))
    }
}

fn is_root() -> bool {
    Command::new(ID)
        .arg("-u")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.trim().parse::<u32>().ok())
        == Some(0)
}

/// 执行只读的 networksetup 命令并返回标准输出，失败时附带命令输出信息报错。
fn run_read(args: &[&str]) -> Result<String, String> {
    let output = Command::new(NETWORKSETUP)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run networksetup: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "networksetup {} failed: {} {}",
            args.join(" "),
            stdout.trim(),
            stderr.trim()
        )
        .trim()
        .to_owned());
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

fn read_proxy(service: &str, secure: bool) -> Result<NetworkProxy, String> {
    let command = if secure {
        "-getsecurewebproxy"
    } else {
        "-getwebproxy"
    };
    let output = run_read(&[command, service])?;
    parse_proxy_output(&output)
}

fn read_socks_proxy(service: &str) -> Result<NetworkProxy, String> {
    let output = run_read(&["-getsocksfirewallproxy", service])?;
    parse_proxy_output(&output)
}

/// 解析 networksetup 的代理详情输出，提取 Enabled、Server 与 Port 字段。
fn parse_proxy_output(output: &str) -> Result<NetworkProxy, String> {
    let enabled = field(output, "Enabled").ok_or("Enabled field is missing")?;
    let enabled = match enabled {
        "Yes" => true,
        "No" => false,
        other => return Err(format!("invalid Enabled value {other:?}")),
    };
    let server = field(output, "Server").unwrap_or_default().to_owned();
    let port = field(output, "Port")
        .ok_or("Port field is missing")?
        .parse::<u16>()
        .map_err(|error| format!("invalid Port value: {error}"))?;
    Ok(NetworkProxy {
        enabled,
        server,
        port,
    })
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}: ");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
}

/// 当 PAC 代理已启用时推送提示，说明 reqlog 不管理该代理设置。
fn warn_unmanaged_proxies(service: &str, messages: &RuntimeMessages) {
    if read_pac_enabled(service).unwrap_or(false) {
        messages.push("Automatic proxy configuration (PAC) is enabled; reqlog does not manage it.");
    }
}

fn read_pac_enabled(service: &str) -> Result<bool, String> {
    let output = run_read(&["-getautoproxyurl", service])?;
    match field(&output, "Enabled") {
        Some("Yes") => Ok(true),
        Some("No") => Ok(false),
        Some(other) => Err(format!("invalid Enabled value {other:?}")),
        None => Err("Enabled field is missing".to_owned()),
    }
}

fn active_service() -> Result<String, String> {
    if let Ok(device) = default_interface() {
        let output = run_read(&["-listnetworkserviceorder"])?;
        if let Some(service) = parse_service_for_device(&output, &device) {
            return Ok(service);
        }
    }
    let output = run_read(&["-listallnetworkservices"])?;
    parse_first_enabled_service(&output)
        .ok_or_else(|| "no enabled network services found".to_owned())
}

fn default_interface() -> Result<String, String> {
    let output = Command::new(ROUTE)
        .args(["-n", "get", "default"])
        .output()
        .map_err(|error| format!("failed to run route: {error}"))?;
    if !output.status.success() {
        return Err("could not query the default route".to_owned());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_route_interface(&stdout).ok_or_else(|| "default route has no interface".to_owned())
}

fn parse_route_interface(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("interface:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

/// 从 networksetup 的服务顺序输出中找到指定网卡设备对应的网络服务名。
fn parse_service_for_device(output: &str, device: &str) -> Option<String> {
    let mut current_service = None;
    for line in output.lines() {
        let line = line.trim();
        let Some(inner) = line.strip_prefix('(') else {
            continue;
        };
        if let Some((_, remaining)) = inner.rsplit_once("Device: ") {
            let device_name = remaining.split(')').next().unwrap_or(remaining).trim();
            if device_name == device {
                return current_service;
            }
            current_service = None;
        } else if let Some((_, service)) = inner.split_once(") ") {
            current_service = Some(service.trim().to_owned());
        }
    }
    None
}

fn parse_first_enabled_service(output: &str) -> Option<String> {
    output
        .lines()
        .skip(1)
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('*'))
        .map(str::to_owned)
}

fn describe_current(service: &str) -> String {
    let http = read_proxy(service, false)
        .map(|proxy| describe_proxy(&proxy))
        .unwrap_or_else(|error| format!("unavailable ({error})"));
    let https = read_proxy(service, true)
        .map(|proxy| describe_proxy(&proxy))
        .unwrap_or_else(|error| format!("unavailable ({error})"));
    let socks = read_socks_proxy(service)
        .map(|proxy| describe_proxy(&proxy))
        .unwrap_or_else(|error| format!("unavailable ({error})"));
    format!("service={service:?}; HTTP={http}; HTTPS={https}; SOCKS={socks}")
}

fn describe_proxy(proxy: &NetworkProxy) -> String {
    if proxy.enabled {
        format!("enabled {}:{}", proxy.server, proxy.port)
    } else {
        format!("disabled ({}:{})", proxy.server, proxy.port)
    }
}

fn manual_recovery(saved: &SavedProxyState) -> String {
    let mut commands = vec![
        manual_proxy_command("webproxy", "webproxystate", &saved.service, &saved.http),
        manual_proxy_command(
            "securewebproxy",
            "securewebproxystate",
            &saved.service,
            &saved.https,
        ),
    ];
    if let Some(socks) = &saved.socks {
        commands.push(manual_proxy_command(
            "socksfirewallproxy",
            "socksfirewallproxystate",
            &saved.service,
            socks,
        ));
    }
    commands.join("\n")
}

/// 生成用于手动恢复指定代理设置的 networksetup 命令文本，参数均做 shell 转义。
fn manual_proxy_command(
    set_name: &str,
    state_name: &str,
    service: &str,
    proxy: &NetworkProxy,
) -> String {
    let mut lines = Vec::new();
    if !proxy.server.is_empty() && proxy.port != 0 {
        lines.push(format!(
            "sudo networksetup -set{set_name} {} {} {}",
            shell_quote(service),
            shell_quote(&proxy.server),
            proxy.port
        ));
    }
    lines.push(format!(
        "sudo networksetup -set{state_name} {} {}",
        shell_quote(service),
        if proxy.enabled { "on" } else { "off" }
    ));
    lines.join("\n")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::listen::SYSTEM_LISTEN;

    fn saved_state(socks: Option<NetworkProxy>) -> SavedProxyState {
        SavedProxyState {
            version: STATE_VERSION,
            service: "Wi-Fi".to_owned(),
            http: NetworkProxy {
                enabled: true,
                server: "127.0.0.1".to_owned(),
                port: 7897,
            },
            https: NetworkProxy {
                enabled: true,
                server: "127.0.0.1".to_owned(),
                port: 7898,
            },
            socks,
            managed_host: "127.0.0.1".to_owned(),
            managed_port: SYSTEM_LISTEN.port(),
        }
    }

    #[test]
    fn proxy_output_is_parsed() {
        let output =
            "Enabled: Yes\nServer: 127.0.0.1\nPort: 7897\nAuthenticated Proxy Enabled: 0\n";

        let proxy = parse_proxy_output(output).unwrap();

        assert!(proxy.enabled);
        assert_eq!(proxy.server, "127.0.0.1");
        assert_eq!(proxy.port, 7897);
    }

    #[test]
    fn route_and_service_order_are_parsed() {
        let route = "   route to: default\n  interface: en0\n";
        let order = "An asterisk (*) denotes a disabled service.\n(1) Thunderbolt Bridge\n(Hardware Port: Thunderbolt Bridge, Device: bridge0)\n\n(2) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n";

        let device = parse_route_interface(route).unwrap();

        assert_eq!(device, "en0");
        assert_eq!(
            parse_service_for_device(order, &device),
            Some("Wi-Fi".to_owned())
        );
    }

    #[test]
    fn first_enabled_service_skips_disabled_entries() {
        let output = "An asterisk (*) denotes a disabled service.\n* Thunderbolt Bridge\nWi-Fi\n";

        assert_eq!(
            parse_first_enabled_service(output),
            Some("Wi-Fi".to_owned())
        );
    }

    #[test]
    fn older_state_without_socks_can_still_be_loaded() {
        let path = tempfile::NamedTempFile::new().unwrap();
        let contents = format!(
            r#"{{
            "version": 1,
            "service": "Wi-Fi",
            "http": {{"enabled": true, "server": "127.0.0.1", "port": 7897}},
            "https": {{"enabled": true, "server": "127.0.0.1", "port": 7898}},
            "managed_host": "127.0.0.1",
            "managed_port": {}
        }}"#,
            SYSTEM_LISTEN.port()
        );
        std::fs::write(path.path(), contents).unwrap();

        let state = read_state(path.path()).unwrap();

        assert_eq!(state.version, 1);
        assert!(state.socks.is_none());
    }

    #[test]
    fn manual_recovery_restores_socks_proxy() {
        let saved = saved_state(Some(NetworkProxy {
            enabled: true,
            server: "127.0.0.1".to_owned(),
            port: 7899,
        }));

        let recovery = manual_recovery(&saved);

        assert!(
            recovery.contains("sudo networksetup -setsocksfirewallproxy 'Wi-Fi' '127.0.0.1' 7899")
        );
        assert!(recovery.contains("sudo networksetup -setsocksfirewallproxystate 'Wi-Fi' on"));
    }

    #[test]
    fn manual_recovery_omits_socks_for_older_state() {
        let recovery = manual_recovery(&saved_state(None));

        assert!(!recovery.contains("socksfirewallproxy"));
    }
}
