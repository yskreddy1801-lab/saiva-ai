use std::process::Command;

fn saiva() -> Command {
    Command::new(env!("CARGO_BIN_EXE_saiva"))
}

fn assert_offline_cli_fails(command: &str) {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("runtime.lock");
    std::fs::write(&lock, b"keep-lock-pid").unwrap();

    let output = saiva()
        .env("SAIVA_RUNTIME_DIR", dir.path())
        .env("SAIVA_STT", "fixture")
        .env("SAIVA_BRAIN", "fake:demo")
        .arg(command)
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "{command} must fail when no daemon is reachable: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let err = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        err.contains("SAIVA_RUNTIME_DIR") && err.contains("cannot reach the daemon"),
        "{command} must mention the pipe/runtime hint: {err}"
    );
    assert_eq!(
        std::fs::read(&lock).unwrap(),
        b"keep-lock-pid",
        "{command} must not overwrite runtime.lock"
    );
}

#[test]
fn status_without_daemon_fails_honestly_and_leaves_runtime_lock() {
    assert_offline_cli_fails("status");
}

#[test]
fn listen_without_daemon_fails_honestly_and_leaves_runtime_lock() {
    assert_offline_cli_fails("listen");
}

#[test]
fn resume_without_daemon_fails_honestly_and_leaves_runtime_lock() {
    assert_offline_cli_fails("resume");
}

#[test]
fn pause_and_stop_without_daemon_keep_offline_contract() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("runtime.lock");
    std::fs::write(&lock, b"keep-lock-pid").unwrap();

    for command in ["pause", "stop"] {
        let output = saiva()
            .env("SAIVA_RUNTIME_DIR", dir.path())
            .args(["--json", command])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{command} offline contract should stay success: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("\"daemon\": false") || stdout.contains("\"daemon\":false"),
            "{command} should report daemon:false, got {stdout}"
        );
    }
    assert_eq!(std::fs::read(&lock).unwrap(), b"keep-lock-pid");
}
