use saiva_core::ExecutionMode;
use saiva_daemon::{client_call, run_daemon};
use saiva_protocol::{IpcMethod, IpcRequest, Origin};
use serde_json::json;

#[tokio::test]
async fn daemon_ipc_round_trip_status_voice_and_run() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
    std::env::set_var("SAIVA_STT", "fixture");
    // Keep the brain offline and deterministic regardless of OPENAI_API_KEY.
    std::env::set_var("SAIVA_BRAIN", "fake:demo");
    let server = tokio::spawn(async move {
        let _ = run_daemon(ExecutionMode::DryRun).await;
    });

    wait_for_daemon().await;

    let ping = client_call(IpcRequest::new("1", IpcMethod::Ping, json!({})))
        .await
        .unwrap();
    assert!(ping.ok);

    let status = client_call(IpcRequest::new("2", IpcMethod::Status, json!({})))
        .await
        .unwrap();
    assert!(status.ok);
    let status_body = status.result.unwrap();
    assert_eq!(status_body["pill"], "Listening");
    assert_eq!(status_body["onboarding"], true);
    assert_eq!(status_body["local_only"], true);

    let onset = saiva_core::tone(
        saiva_core::WINDOW_SAMPLES * (saiva_core::ONSET_WINDOWS + 2),
        5_000,
    );
    let barge = client_call(IpcRequest::new(
        "v1",
        IpcMethod::Voice,
        json!({ "samples": onset }),
    ))
    .await
    .unwrap();
    assert!(barge.ok, "{barge:?}");
    assert_eq!(barge.result.unwrap()["barge_in"], true);

    let pause = vec![0i16; saiva_core::WINDOW_SAMPLES * 70];
    let done = client_call(IpcRequest::new(
        "v2",
        IpcMethod::Voice,
        json!({ "samples": pause }),
    ))
    .await
    .unwrap();
    assert!(done.ok, "{done:?}");
    let voice = done.result.unwrap();
    assert_eq!(voice["transcript"], "scroll down");
    // "scroll down" now goes to the AI brain, which plans it with screen context.
    assert_eq!(voice["skipped_llm"], false);

    let run = client_call(IpcRequest::new(
        "3",
        IpcMethod::Run,
        json!({"text": "copy", "mode": "dry_run"}),
    ))
    .await
    .unwrap();
    assert!(run.ok, "{run:?}");
    assert_eq!(run.result.unwrap()["skipped_llm"], true);

    let confirm = client_call(IpcRequest {
        v: 1,
        id: "4".into(),
        method: IpcMethod::Confirm,
        origin: Some(Origin::Mcp),
        params: json!({}),
    })
    .await
    .unwrap();
    assert!(!confirm.ok);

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
