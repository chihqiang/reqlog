use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::Command;

use super::{Backend, CheckResult, TrustState, output_detail, shell_quote};

const SECURITY: &str = "/usr/bin/security";
const OSASCRIPT: &str = "/usr/bin/osascript";
const SYSTEM_KEYCHAIN: &str = "/Library/Keychains/System.keychain";

pub(super) struct MacBackend;

impl Backend for MacBackend {
    /// 调用 `security verify-cert` 校验证书的信任状态。
    /// 校验成功返回 `Trusted`；失败时根据输出中的 `CSSMERR_TP_NOT_TRUSTED` 区分 `NotTrusted` 与 `Unknown`，并附带命令输出详情。
    fn check(&self, certificate: &Path, _fingerprint: &str) -> CheckResult {
        let output = Command::new(SECURITY)
            .args(["verify-cert", "-c"])
            .arg(certificate)
            .args(["-p", "basic", "-l", "-L"])
            .output();

        match output {
            Ok(output) if output.status.success() => CheckResult {
                state: TrustState::Trusted,
                detail: None,
            },
            Ok(output) => {
                let detail = output_detail(&output);
                if detail.contains("CSSMERR_TP_NOT_TRUSTED") {
                    CheckResult {
                        state: TrustState::NotTrusted,
                        detail: Some(detail),
                    }
                } else {
                    CheckResult {
                        state: TrustState::Unknown,
                        detail: Some(detail),
                    }
                }
            }
            Err(error) => CheckResult {
                state: TrustState::Unknown,
                detail: Some(format!("failed to run security verify-cert: {error}")),
            },
        }
    }

    fn install(&self, certificate: &Path) -> Result<(), String> {
        let certificate = certificate
            .to_str()
            .ok_or_else(|| "CA certificate path is not valid UTF-8".to_owned())?;
        run_admin_security(&[
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-k",
            SYSTEM_KEYCHAIN,
            certificate,
        ])
    }

    fn uninstall(&self, certificate: &Path, _fingerprint: &str) -> Result<(), String> {
        let certificate = certificate
            .to_str()
            .ok_or_else(|| "CA certificate path is not valid UTF-8".to_owned())?;
        run_admin_security(&["remove-trusted-cert", "-d", certificate])
    }

    fn cleanup_certificate(&self, _certificate: &Path, fingerprint: &str) -> Result<(), String> {
        let fingerprint = fingerprint.to_ascii_uppercase();
        let hashes = reqlog_certificate_hashes()?;
        if hashes.iter().any(|hash| hash == &fingerprint) {
            delete_certificate(&fingerprint)?;
        }
        for hash in hashes.into_iter().filter(|hash| hash != &fingerprint) {
            let _ = delete_certificate(&hash);
        }
        Ok(())
    }

    fn manual_install(&self, certificate: &Path) -> String {
        format!(
            "sudo security add-trusted-cert -d -r trustRoot -k {SYSTEM_KEYCHAIN} {}",
            shell_quote(&certificate.to_string_lossy())
        )
    }

    fn manual_uninstall(&self, certificate: &Path, fingerprint: &str) -> String {
        format!(
            "sudo security remove-trusted-cert -d {}\nsudo security delete-certificate -Z {} {SYSTEM_KEYCHAIN}",
            shell_quote(&certificate.to_string_lossy()),
            shell_quote(&fingerprint.to_ascii_uppercase())
        )
    }

    fn old_ca_warning(&self, _certificate: &Path, _fingerprint: &str) -> Option<String> {
        let admin = Command::new(SECURITY)
            .args(["dump-trust-settings", "-d"])
            .output();
        let user = Command::new(SECURITY).arg("dump-trust-settings").output();
        let mut settings = String::new();
        for output in [admin, user].into_iter().flatten() {
            settings.push_str(&String::from_utf8_lossy(&output.stdout));
        }
        if settings.contains("reqlog CA") {
            Some(super::OLD_CA_WARNING.to_owned())
        } else {
            None
        }
    }
}

fn delete_certificate(fingerprint: &str) -> Result<(), String> {
    let fingerprint = fingerprint.to_ascii_uppercase();
    match run_admin_security(&["delete-certificate", "-Z", &fingerprint, SYSTEM_KEYCHAIN]) {
        Ok(()) => Ok(()),
        Err(detail) if detail.to_ascii_lowercase().contains("could not be found") => Ok(()),
        Err(detail) => Err(detail),
    }
}

/// 在系统钥匙串中查找所有名称为 `reqlog CA` 的证书，并从 `security` 输出中解析出大写的 SHA-256 哈希。
fn reqlog_certificate_hashes() -> Result<Vec<String>, String> {
    let output = Command::new(SECURITY)
        .args([
            "find-certificate",
            "-a",
            "-c",
            "reqlog CA",
            "-Z",
            SYSTEM_KEYCHAIN,
        ])
        .output()
        .map_err(|error| format!("failed to start security find-certificate: {error}"))?;
    if !output.status.success() {
        return Err(output_detail(&output));
    }
    Ok(parse_sha256_hashes(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

fn parse_sha256_hashes(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let value = line.split_once("SHA-256 hash:")?.1.trim();
            (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| value.to_ascii_uppercase())
        })
        .collect()
}

/// 以管理员权限执行 `security` 命令：交互终端下调用 sudo，否则通过 osascript 提权运行，参数经 shell 转义后拼接。
fn run_admin_security(arguments: &[&str]) -> Result<(), String> {
    if io::stdin().is_terminal() {
        match Command::new("sudo").arg(SECURITY).args(arguments).status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                return Err(format!("administrator command exited with {status}"));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("failed to start sudo: {error}")),
        }
    }

    let mut command = SECURITY.to_owned();
    for argument in arguments {
        command.push(' ');
        command.push_str(&shell_quote(argument));
    }

    let output = Command::new(OSASCRIPT)
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script (item 1 of argv) with administrator privileges",
            "-e",
            "end run",
        ])
        .arg(command)
        .output()
        .map_err(|error| format!("failed to start osascript: {error}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(output_detail(&output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_commands_are_shell_quoted_in_manual_steps() {
        let path = Path::new("/tmp/reqlog CA/ca.crt");
        let install = MacBackend.manual_install(path);
        let uninstall = MacBackend.manual_uninstall(path, "abc123");

        assert!(install.contains("'/tmp/reqlog CA/ca.crt'"));
        assert!(uninstall.contains("'/tmp/reqlog CA/ca.crt'"));
        assert!(uninstall.contains("delete-certificate -Z 'ABC123'"));
    }

    #[test]
    fn finds_sha256_hashes_in_security_output() {
        let fingerprint = "ABCDEF0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789";
        let output = format!(
            "SHA-256 hash: {fingerprint}\nSHA-1 hash: ABC123\nkeychain: \"/Library/Keychains/System.keychain\"\n"
        );

        assert_eq!(
            parse_sha256_hashes(&output),
            vec![fingerprint.to_ascii_uppercase()]
        );
    }
}
