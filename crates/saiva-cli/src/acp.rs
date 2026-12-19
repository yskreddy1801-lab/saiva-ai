use saiva_daemon::Owner;
use saiva_protocol::{IpcMethod, IpcRequest, Origin};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// ACP uplink entrypoint. Permission prompts route through the local Confirm
/// card; ACP callers cannot approve them.
pub async fn serve_stdio(
    owner: &mut Owner,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line)?;
        let resp = handle(owner, req).await;
        stdout
            .write_all(serde_json::to_string(&resp)?.as_bytes())
            .await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

pub async fn handle(owner: &mut Owner, req: Value) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"prompt": true},
                "authMethods": []
            }
        }),
        "session/prompt" => {
            let text = req["params"]["prompt"].as_str().unwrap_or("").to_string();
            let ipc = IpcRequest {
                v: 1,
                id: "acp".into(),
                method: IpcMethod::Run,
                origin: Some(Origin::Acp),
                params: json!({"text": text}),
            };
            let resp = owner.handle(ipc).await;
            if owner.session.status().pending_confirm.is_some() {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "stopReason": "permission",
                        "needsLocalConfirm": true
                    }
                })
            } else if resp.ok {
                json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": "done", "output": resp.result}})
            } else {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": resp.error}})
            }
        }
        "session/cancel" => {
            let ipc = IpcRequest::new("acp", IpcMethod::Stop, json!({}));
            let _ = owner.handle(ipc).await;
            json!({"jsonrpc": "2.0", "id": id, "result": {}})
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("unknown method {method}")}
        }),
    }
}
