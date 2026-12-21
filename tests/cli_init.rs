use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn run_init(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reqlog"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("REQLOG_TEST_SKIP_CA_INSTALL", "1")
        .output()
        .expect("failed to run reqlog")
}

fn run_init_ok(home: &Path, args: &[&str]) -> String {
    let output = run_init(home, args);
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout must be UTF-8")
}

fn initialized_home() -> (TempDir, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().to_path_buf();
    let stdout = run_init_ok(&home, &["init"]);
    assert!(stdout.contains("Data directory:"));
    (temporary, home)
}

#[test]
fn init_creates_layout_and_is_idempotent() {
    let (_temporary, home) = initialized_home();
    let root = reqlog::config::paths::data_dir_path_in(&home);

    assert!(root.join("ca.crt").is_file());
    assert!(root.join("ca.key").is_file());
    assert!(!root.join("sessions").exists());
    assert!(root.join("state").is_dir());
    let certificate_before = fs::read(root.join("ca.crt")).unwrap();

    let stdout = run_init_ok(&home, &["init"]);

    assert!(stdout.contains("(existing)"));
    assert_eq!(fs::read(root.join("ca.crt")).unwrap(), certificate_before);
}

#[test]
fn init_renew_ca_replaces_ca() {
    let (_temporary, home) = initialized_home();
    let root = reqlog::config::paths::data_dir_path_in(&home);
    let certificate_before = fs::read(root.join("ca.crt")).unwrap();
    let key_before = fs::read(root.join("ca.key")).unwrap();

    let stdout = run_init_ok(&home, &["init", "--renew-ca"]);

    assert!(stdout.contains("(renewed)"));
    assert_ne!(fs::read(root.join("ca.crt")).unwrap(), certificate_before);
    assert_ne!(fs::read(root.join("ca.key")).unwrap(), key_before);
}
