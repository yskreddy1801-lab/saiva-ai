use saiva_daemon::Owner;
use saiva_protocol::{IpcMethod, IpcRequest, Origin};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const TOOLS: &[(&str, &str)] = &[
    (
        "desktop_observe",
        "Capture a HUD-excluded screenshot and display geometry.",
    ),
    (
        "desktop_act",
        "Submit one pointer/key action. Risky actions wait at local Confirm.",
    ),
    (
        "overlay_annotate",
        "Draw click-through Guide highlights or clear them.",
    ),
    ("session_status", "Read current session state and HUD pill."),
    ("session_resume", "Resume a paused session."),
    ("session_stop", "Halt automation and release held inputs."),
];

pub async fn serve_stdio(owner: &mut Owner) -> anyhow_lite::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line)?;
        let resp = handle_rpc(owner, req).await;
        stdout
            .write_all(serde_json::to_string(&resp)?.as_bytes())
            .await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

pub async fn handle_rpc(owner: &mut Owner, req: Value) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "serverInfo": {"name": "saiva", "version": "0.1.0"},
                "capabilities": {"tools": {}}
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": TOOLS.iter().map(|(name, desc)| json!({
                    "name": name,
                    "description": desc,
                    "inputSchema": {"type": "object"}
                })).collect::<Vec<_>>()
            }
        }),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = req["params"]["arguments"].clone();
            match call_tool(owner, name, args).await {
                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32000, "message": err}
                }),
            }
        }
        "notifications/initialized" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("unknown method {method}")}
        }),
    }
}

async fn call_tool(owner: &mut Owner, name: &str, args: Value) -> Result<Value, String> {
    let (method, params) = match name {
        "desktop_observe" => (IpcMethod::Observe, json!({})),
        "desktop_act" => (
            IpcMethod::Act,
            json!({"command": args.get("command").and_then(|v| v.as_str()).unwrap_or("")}),
        ),
        "overlay_annotate" => (
            IpcMethod::Annotate,
            json!({"command": args.get("command").and_then(|v| v.as_str()).unwrap_or("guide clear")}),
        ),
        "session_status" => (IpcMethod::Status, json!({})),
        "session_resume" => (IpcMethod::Resume, json!({})),
        "session_stop" => (IpcMethod::Stop, json!({})),
        other => return Err(format!("unknown tool {other}")),
    };
    let req = IpcRequest {
        v: 1,
        id: "mcp".into(),
        method,
        origin: Some(Origin::Mcp),
        params,
    };
    let resp = owner.handle(req).await;
    if resp.ok {
        Ok(json!({
            "content": [{"type": "text", "text": resp.result.unwrap_or(json!({})).to_string()}]
        }))
    } else {
        Err(resp.error.unwrap_or_else(|| "mcp tool failed".into()))
    }
}

mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}
