use saiva_core::{AuditLogger, ExecutionMode};
#[cfg(windows)]
use saiva_daemon::endpoint;
use saiva_daemon::{client_call, run_daemon};
use saiva_protocol::{IpcMethod, IpcRequest, Origin};
use serde_json::json;

#[tokio::test]
async fn daemon_ipc_exposes_app_policy_and_records_audit_log() {
    let dir = tempfile::tempdir().unwrap();
    let audit_path = dir.path().join("custom_audit.jsonl");

    std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
    std::env::set_var("SAIVA_STT", "fixture");
    std::env::set_var("SAIVA_BRAIN", "fake:demo");
    std::env::set_var("SAIVA_APP_POLICY", "1");
    std::env::set_var("SAIVA_AUDIT_LOG", "1");
    std::env::set_var("SAIVA_AUDIT_LOG_PATH", &audit_path);

    // Scoped Windows named pipe when SAIVA_RUNTIME_DIR is set
    #[cfg(windows)]
    {
        let ep = endpoint();
        assert!(
            ep.starts_with(r"\\.\pipe\saiva-") && ep != r"\\.\pipe\saiva",
            "expected scoped Windows pipe, got {ep}"
        );
    }

    let server = tokio::spawn(async move {
        let _ = run_daemon(ExecutionMode::DryRun).await;
    });

    wait_for_daemon().await;

    let status = client_call(IpcRequest::new("s1", IpcMethod::Status, json!({})))
        .await
        .unwrap();
    assert!(status.ok, "{status:?}");
    let body = status.result.unwrap();
    assert_eq!(body["app_policy"]["enabled"], true);
    assert!(body["app_policy"]["builtin_rules"].as_u64().unwrap() >= 10);
    assert_eq!(body["audit_log"]["enabled"], true);
    assert_eq!(body["audit_log"]["entry_count"], 0);

    // Execute an instant command containing a secret-like string in a Run turn
    let run = client_call(IpcRequest::new(
        "r1",
        IpcMethod::Run,
        json!({"text": "copy", "mode": "dry_run"}),
    ))
    .await
    .unwrap();
    assert!(run.ok, "{run:?}");

    // Non-physical Confirm should be rejected and audited
    let confirm = client_call(IpcRequest {
        v: 1,
        id: "c1".into(),
        method: IpcMethod::Confirm,
        origin: Some(Origin::Mcp),
        params: json!({}),
    })
    .await
    .unwrap();
    assert!(!confirm.ok);

    let status2 = client_call(IpcRequest::new("s2", IpcMethod::Status, json!({})))
        .await
        .unwrap();
    assert!(status2.ok);
    let count = status2.result.unwrap()["audit_log"]["entry_count"]
        .as_u64()
        .unwrap();
    assert!(count >= 2, "expected >= 2 audit entries, got {count}");

    let entries = AuditLogger::tail(&audit_path, 20).unwrap();
    assert!(entries.len() >= 2, "{entries:?}");
    assert!(entries
        .iter()
        .any(|e| e.event_type == saiva_core::AuditEventType::Confirm));

    server.abort();
}

async fn wait_for_daemon() {
    for _ in 0..50 {
        if client_call(IpcRequest::new("wait", IpcMethod::Ping, json!({})))
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("daemon endpoint did not appear");
}
