use saiva_cli::mcp::handle_rpc;
use saiva_core::ExecutionMode;
use saiva_daemon::Owner;
use serde_json::json;

#[tokio::test]
async fn mcp_tools_list_and_status() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
    let mut owner = Owner::start(ExecutionMode::DryRun).unwrap();
    let listed = handle_rpc(
        &mut owner,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);

    let status = handle_rpc(
        &mut owner,
        json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"tools/call",
            "params":{"name":"session_status","arguments":{}}
        }),
    )
    .await;
    assert!(status.get("result").is_some(), "{status}");

    let observe = handle_rpc(
        &mut owner,
        json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":"desktop_observe","arguments":{}}
        }),
    )
    .await;
    assert!(observe.get("result").is_some(), "{observe}");
}

#[test]
fn tui_snapshot_lists_skydive_like_pills() {
    let lines = saiva_cli::tui::snapshot_lines(saiva_core::HudPill::Listening);
    assert!(lines[0].contains("Listening"));
}
