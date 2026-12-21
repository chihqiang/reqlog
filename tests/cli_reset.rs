use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reqlog"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("REQLOG_TEST_SKIP_CA_INSTALL", "1")
        .output()
        .expect("failed to run reqlog")
}

fn initialize(home: &Path) {
    let output = run(home, &["init"]);
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn reset_removes_data_without_a_confirmation_flag() {
    let temporary = tempfile::tempdir().unwrap();
    initialize(temporary.path());
    let extra = reqlog::config::paths::data_dir_path_in(temporary.path()).join("extra.txt");
    fs::write(&extra, b"keep until confirmed").unwrap();

    let output = run(temporary.path(), &["reset"]);

    assert!(
        output.status.success(),
        "reset failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!extra.exists());
    assert!(!reqlog::config::paths::data_dir_path_in(temporary.path()).exists());
}

#[test]
fn reset_without_data_is_a_no_op() {
    let temporary = tempfile::tempdir().unwrap();

    let output = run(temporary.path(), &["reset"]);

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("No reqlog data directory exists"));
}

#[test]
fn reset_without_the_ca_certificate_keeps_data() {
    let temporary = tempfile::tempdir().unwrap();
    initialize(temporary.path());
    fs::remove_file(reqlog::config::paths::data_dir_path_in(temporary.path()).join("ca.crt"))
        .unwrap();

    let output = run(temporary.path(), &["reset"]);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("CA certificate is missing"));
    assert!(reqlog::config::paths::data_dir_path_in(temporary.path()).is_dir());
}
