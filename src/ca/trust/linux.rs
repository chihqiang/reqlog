use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Backend, CheckResult, TrustState, output_detail, shell_quote};

const TRUST_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/ca-bundle.pem",
    "/var/lib/ca-certificates/ca-bundle.pem",
];

struct Store {
    anchors_path: PathBuf,
    update_command: &'static str,
}

pub(super) struct LinuxBackend;

impl Backend for LinuxBackend {
    /// 逐个读取常见 Linux CA bundle，解析 PEM 证书并与给定 SHA-256 指纹比对。
    /// 任一 bundle 命中即返回 `Trusted`，可解析但未命中返回 `NotTrusted`，全部不可读或解析失败时返回 `Unknown` 并说明原因。
    fn check(&self, _certificate: &Path, fingerprint: &str) -> CheckResult {
        let mut readable = false;
        let mut parsed = false;
        for bundle in TRUST_BUNDLES {
            let bytes = match fs::read(bundle) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            };
            readable = true;
            if let Some(matches) = bundle_has_fingerprint(&bytes, fingerprint) {
                parsed = true;
                if matches {
                    return CheckResult {
                        state: TrustState::Trusted,
                        detail: None,
                    };
                }
            }
        }

        if parsed {
            CheckResult {
                state: TrustState::NotTrusted,
                detail: None,
            }
        } else if readable {
            CheckResult {
                state: TrustState::Unknown,
                detail: Some("system CA bundle files could not be parsed".to_owned()),
            }
        } else {
            CheckResult {
                state: TrustState::Unknown,
                detail: Some("no readable system CA bundle was found".to_owned()),
            }
        }
    }

    fn install(&self, certificate: &Path) -> Result<(), String> {
        let store = detect_store().ok_or_else(|| {
            "no supported Linux system trust-store directory was detected".to_owned()
        })?;
        run_admin_script(&install_script(certificate, &store))
    }

    fn uninstall(&self, _certificate: &Path, _fingerprint: &str) -> Result<(), String> {
        let store = detect_store().ok_or_else(|| {
            "no supported Linux system trust-store directory was detected".to_owned()
        })?;
        run_admin_script(&uninstall_script(&store))
    }

    fn manual_install(&self, certificate: &Path) -> String {
        match detect_store() {
            Some(store) => format!(
                "sudo install -m 0644 {} {}\nsudo {}",
                shell_quote(&certificate.to_string_lossy()),
                shell_quote(&store.anchors_path.to_string_lossy()),
                store.update_command
            ),
            None => "No supported system trust store was detected. Add the CA certificate to the system trust store manually.".to_owned(),
        }
    }

    fn manual_uninstall(&self, _certificate: &Path, _fingerprint: &str) -> String {
        match detect_store() {
            Some(store) => format!(
                "sudo rm -f {}\nsudo {}",
                shell_quote(&store.anchors_path.to_string_lossy()),
                store.update_command
            ),
            None => "No supported system trust store was detected. Remove the CA certificate from the system trust store manually.".to_owned(),
        }
    }

    fn old_ca_warning(&self, _certificate: &Path, fingerprint: &str) -> Option<String> {
        for bundle in TRUST_BUNDLES {
            let Ok(bytes) = fs::read(bundle) else {
                continue;
            };
            if bundle_contains_other_reqlog_ca(&bytes, fingerprint) {
                return Some(super::OLD_CA_WARNING.to_owned());
            }
        }
        None
    }
}

/// 按发行版顺序探测系统 CA 信任库目录，返回首个存在目录对应的锚点证书路径及其证书更新命令。
fn detect_store() -> Option<Store> {
    const CANDIDATES: &[(&str, &str, &str)] = &[
        (
            "/etc/pki/ca-trust/source/anchors",
            "reqlog-ca.pem",
            "update-ca-trust extract",
        ),
        (
            "/usr/local/share/ca-certificates",
            "reqlog-ca.crt",
            "update-ca-certificates",
        ),
        (
            "/etc/ca-certificates/trust-source/anchors",
            "reqlog-ca.crt",
            "trust extract-compat",
        ),
        (
            "/usr/share/pki/trust/anchors",
            "reqlog-ca.pem",
            "update-ca-certificates",
        ),
    ];

    for (directory, filename, update_command) in CANDIDATES {
        if Path::new(directory).is_dir() {
            return Some(Store {
                anchors_path: Path::new(directory).join(filename),
                update_command,
            });
        }
    }
    None
}

fn install_script(certificate: &Path, store: &Store) -> String {
    let certificate = certificate.to_string_lossy();
    let anchors_path = store.anchors_path.to_string_lossy();
    format!(
        "install -m 0644 {} {} && {}",
        shell_quote(&certificate),
        shell_quote(&anchors_path),
        store.update_command
    )
}

fn uninstall_script(store: &Store) -> String {
    let anchors_path = store.anchors_path.to_string_lossy();
    format!(
        "rm -f {} && {}",
        shell_quote(&anchors_path),
        store.update_command
    )
}

/// 以管理员权限执行 shell 脚本：已是 root 时直接运行，交互终端下使用 sudo，否则通过 pkexec 提权并捕获其输出。
fn run_admin_script(script: &str) -> Result<(), String> {
    if is_root() {
        let status = Command::new("/bin/sh")
            .args(["-c", script])
            .status()
            .map_err(|error| format!("failed to run /bin/sh: {error}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("administrator command exited with {status}"))
        };
    }

    if io::stdin().is_terminal() {
        let status = Command::new("sudo")
            .args(["/bin/sh", "-c", script])
            .status()
            .map_err(|error| format!("failed to start sudo: {error}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("administrator command exited with {status}"))
        };
    }

    let output = Command::new("pkexec")
        .args(["/bin/sh", "-c", script])
        .output()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                "administrator privileges are required, and no terminal or pkexec is available"
                    .to_owned()
            } else {
                format!("failed to start pkexec: {error}")
            }
        })?;

    if output.status.success() {
        Ok(())
    } else {
        Err(output_detail(&output))
    }
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.trim().parse::<u32>().ok())
        == Some(0)
}

fn bundle_has_fingerprint(bytes: &[u8], fingerprint: &str) -> Option<bool> {
    let certificates = pem::parse_many(bytes).ok()?;
    Some(certificates.iter().any(|certificate| {
        crate::ca::fingerprint_sha256_hex(certificate.contents()) == fingerprint
    }))
}

fn bundle_contains_other_reqlog_ca(bytes: &[u8], fingerprint: &str) -> bool {
    let Ok(certificates) = pem::parse_many(bytes) else {
        return false;
    };
    certificates.iter().any(|certificate| {
        let contents = certificate.contents();
        crate::ca::fingerprint_sha256_hex(contents) != fingerprint
            && contents
                .windows(b"reqlog CA".len())
                .any(|window| window == b"reqlog CA".as_slice())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ca;

    fn generated_fingerprint() -> (String, String) {
        let generated = ca::generate().unwrap();
        let parsed = pem::parse(generated.certificate_pem.as_bytes()).unwrap();
        let fingerprint = ca::fingerprint_sha256_hex(parsed.contents());
        (generated.certificate_pem, fingerprint)
    }

    #[test]
    fn bundle_matching_detects_the_current_certificate() {
        let (certificate_pem, fingerprint) = generated_fingerprint();

        assert_eq!(
            bundle_has_fingerprint(certificate_pem.as_bytes(), &fingerprint),
            Some(true)
        );
        assert_eq!(
            bundle_has_fingerprint(certificate_pem.as_bytes(), &"0".repeat(64)),
            Some(false)
        );
    }

    #[test]
    fn previous_reqlog_ca_is_detected_by_name() {
        let (current_pem, _) = generated_fingerprint();
        let (previous_pem, _) = generated_fingerprint();
        let current = pem::parse(current_pem.as_bytes()).unwrap();
        let current_fingerprint = ca::fingerprint_sha256_hex(current.contents());

        assert!(bundle_contains_other_reqlog_ca(
            previous_pem.as_bytes(),
            &current_fingerprint
        ));
        assert!(!bundle_contains_other_reqlog_ca(
            current_pem.as_bytes(),
            &current_fingerprint
        ));
    }
}
