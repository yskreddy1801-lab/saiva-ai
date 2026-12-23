use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

/// Default tenant id for SaiVa desktop events in memlayer.
pub const DEFAULT_MEMLAYER_TENANT: &str = "saiva";
/// Default application id for SaiVa desktop events in memlayer.
pub const DEFAULT_MEMLAYER_APP: &str = "saiva-desktop";
/// Short retrieve timeout so planning stays snappy and always fails open.
pub const MEMLAYER_RETRIEVE_TIMEOUT_MS: u64 = 1_500;
/// Background ingest timeout for fire-and-forget /v1/events writes.
const MEMLAYER_INGEST_TIMEOUT_MS: u64 = 5_000;

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn default_tenant() -> String {
    DEFAULT_MEMLAYER_TENANT.into()
}

fn default_app() -> String {
    DEFAULT_MEMLAYER_APP.into()
}

pub fn default_actor_id() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default-user".into())
}

fn next_request_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("saiva-req-{ts}-{seq}")
}

/// Optional memlayer v0.4.10 HTTP memory configuration.
/// Secrets never live in config.toml: pass SAIVA_MEMLAYER_TOKEN via env.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemlayerConfig {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default = "default_tenant")]
    pub tenant_id: String,
    #[serde(default = "default_app")]
    pub application_id: String,
    #[serde(default)]
    pub actor_id: Option<String>,
}

impl Default for MemlayerConfig {
    fn default() -> Self {
        Self {
            url: None,
            token_env: None,
            tenant_id: default_tenant(),
            application_id: default_app(),
            actor_id: None,
        }
    }
}

/// One completed turn event sent asynchronously to `POST /v1/events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemlayerTurnEvent {
    pub session_id: String,
    pub request_id: String,
    pub user_input: String,
    pub agent_output: String,
    pub tool_events: Vec<serde_json::Value>,
    pub active_window: Option<String>,
    pub app: Option<String>,
}

impl MemlayerTurnEvent {
    pub fn new(
        session_id: impl Into<String>,
        user_input: impl Into<String>,
        agent_output: impl Into<String>,
        tool_events: Vec<serde_json::Value>,
        active_window: Option<String>,
        app: Option<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            request_id: next_request_id(),
            user_input: user_input.into(),
            agent_output: agent_output.into(),
            tool_events,
            active_window,
            app,
        }
    }
}

/// Pure-Rust HTTP client for memlayer v0.4.10 (`/v1/memories/context` and `/v1/events`).
#[derive(Clone)]
pub struct MemlayerClient {
    retrieve_client: reqwest::Client,
    ingest_client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    tenant_id: String,
    application_id: String,
    actor_id: String,
}

impl fmt::Debug for MemlayerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemlayerClient")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("tenant_id", &self.tenant_id)
            .field("application_id", &self.application_id)
            .field("actor_id", &self.actor_id)
            .finish()
    }
}

impl MemlayerClient {
    /// Build a client from config + environment token. Returns `None` when
    /// memlayer URL is unset or empty.
    pub fn from_config(cfg: &MemlayerConfig) -> Option<Self> {
        let url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let token_env = cfg
            .token_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("SAIVA_MEMLAYER_TOKEN");
        let token = std::env::var(token_env)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let tenant = if cfg.tenant_id.trim().is_empty() {
            default_tenant()
        } else {
            cfg.tenant_id.trim().to_string()
        };
        let app = if cfg.application_id.trim().is_empty() {
            default_app()
        } else {
            cfg.application_id.trim().to_string()
        };
        let actor = cfg
            .actor_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(default_actor_id);
        Self::new(url, token, tenant, app, actor)
    }

    pub fn new(
        base_url: impl Into<String>,
        token: Option<String>,
        tenant_id: impl Into<String>,
        application_id: impl Into<String>,
        actor_id: impl Into<String>,
    ) -> Option<Self> {
        Self::with_timeout(
            base_url,
            token,
            tenant_id,
            application_id,
            actor_id,
            Duration::from_millis(MEMLAYER_RETRIEVE_TIMEOUT_MS),
        )
    }

    pub fn with_timeout(
        base_url: impl Into<String>,
        token: Option<String>,
        tenant_id: impl Into<String>,
        application_id: impl Into<String>,
        actor_id: impl Into<String>,
        retrieve_timeout: Duration,
    ) -> Option<Self> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return None;
        }
        let retrieve_client = reqwest::Client::builder()
            .connect_timeout(retrieve_timeout.min(Duration::from_millis(800)))
            .timeout(retrieve_timeout)
            .build()
            .ok()?;
        let ingest_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_millis(MEMLAYER_INGEST_TIMEOUT_MS))
            .build()
            .ok()?;
        Some(Self {
            retrieve_client,
            ingest_client,
            base_url,
            token: token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            tenant_id: tenant_id.into(),
            application_id: application_id.into(),
            actor_id: actor_id.into(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn build_context_payload(&self, session_id: &str, query: &str) -> serde_json::Value {
        json!({
            "tenant_id": self.tenant_id,
            "application_id": self.application_id,
            "actor_id": self.actor_id,
            "query": query,
            "session_id": session_id,
            "limit": 6,
            "token_budget": 800,
        })
    }

    pub fn build_event_payload(&self, event: &MemlayerTurnEvent) -> serde_json::Value {
        json!({
            "tenant_id": self.tenant_id,
            "application_id": self.application_id,
            "actor_id": self.actor_id,
            "session_id": event.session_id,
            "request_id": event.request_id,
            "user_input": event.user_input,
            "agent_output": event.agent_output,
            "tool_events": event.tool_events,
            "context": {
                "active_window": event.active_window,
                "app": event.app,
            },
        })
    }

    /// Retrieve rendered long-term memory before planning (`POST /v1/memories/context`).
    /// Always fails open on offline server, timeout, HTTP error, or parse error.
    pub async fn retrieve_context(&self, session_id: &str, query: &str) -> Option<String> {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        let url = format!("{}/v1/memories/context", self.base_url);
        let payload = self.build_context_payload(session_id, query);
        let mut req = self.retrieve_client.post(&url).json(&payload);
        if let Some(ref token) = self.token {
            req = req.bearer_auth(token);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, "memlayer context retrieve failed (fail-open)");
                return None;
            }
        };
        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "memlayer context HTTP error (fail-open)");
            return None;
        }
        let body: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(error = %err, "memlayer context JSON decode failed (fail-open)");
                return None;
            }
        };
        extract_rendered_context(&body)
    }

    /// Save a completed turn to `POST /v1/events`.
    pub async fn save_event(&self, event: &MemlayerTurnEvent) -> bool {
        let url = format!("{}/v1/events", self.base_url);
        let payload = self.build_event_payload(event);
        let mut req = self.ingest_client.post(&url).json(&payload);
        if let Some(ref token) = self.token {
            req = req.bearer_auth(token);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => true,
            Ok(resp) => {
                tracing::warn!(status = %resp.status(), "memlayer event save HTTP error (fail-open)");
                false
            }
            Err(err) => {
                tracing::warn!(error = %err, "memlayer event save failed (fail-open)");
                false
            }
        }
    }

    /// Spawn a detached background task to save the turn with 0ms voice latency.
    pub fn spawn_save_event(&self, event: MemlayerTurnEvent) {
        let client = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = client.save_event(&event).await;
            });
        }
    }
}

/// Extract `rendered_context` from either top-level or nested `bundle.rendered_context`.
pub fn extract_rendered_context(body: &serde_json::Value) -> Option<String> {
    body.get("rendered_context")
        .and_then(|v| v.as_str())
        .or_else(|| {
            body.get("bundle")
                .and_then(|b| b.get("rendered_context"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn extracts_top_level_and_nested_rendered_context() {
        let top = json!({"rendered_context": "User prefers Microsoft Edge."});
        assert_eq!(
            extract_rendered_context(&top).as_deref(),
            Some("User prefers Microsoft Edge.")
        );

        let nested =
            json!({"bundle": {"rendered_context": "  Contact Vani Korivi is on Teams.  "}});
        assert_eq!(
            extract_rendered_context(&nested).as_deref(),
            Some("Contact Vani Korivi is on Teams.")
        );

        let empty = json!({"rendered_context": "   "});
        assert!(extract_rendered_context(&empty).is_none());
    }

    #[test]
    fn debug_redacts_bearer_token() {
        let client = MemlayerClient::new(
            "http://127.0.0.1:8000",
            Some("super-secret-token".into()),
            "saiva",
            "saiva-desktop",
            "tester",
        )
        .unwrap();
        let dbg = format!("{client:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn builds_exact_v0410_payloads() {
        let client = MemlayerClient::new(
            "http://127.0.0.1:8000/",
            None,
            "saiva",
            "saiva-desktop",
            "sai",
        )
        .unwrap();
        assert_eq!(client.base_url(), "http://127.0.0.1:8000");

        let ctx = client.build_context_payload("sess-1", "open Teams");
        assert_eq!(ctx["tenant_id"], "saiva");
        assert_eq!(ctx["application_id"], "saiva-desktop");
        assert_eq!(ctx["actor_id"], "sai");
        assert_eq!(ctx["query"], "open Teams");
        assert_eq!(ctx["session_id"], "sess-1");
        assert_eq!(ctx["limit"], 6);
        assert_eq!(ctx["token_budget"], 800);

        let ev = MemlayerTurnEvent {
            session_id: "sess-1".into(),
            request_id: "req-42".into(),
            user_input: "open Teams".into(),
            agent_output: "done".into(),
            tool_events: vec![json!({"outcome": "Executed", "detail": "open Microsoft Teams"})],
            active_window: Some("Microsoft Teams".into()),
            app: Some("Microsoft Teams".into()),
        };
        let payload = client.build_event_payload(&ev);
        assert_eq!(payload["request_id"], "req-42");
        assert_eq!(payload["user_input"], "open Teams");
        assert_eq!(payload["agent_output"], "done");
        assert_eq!(payload["context"]["active_window"], "Microsoft Teams");
        assert_eq!(payload["tool_events"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mock_http_retrieve_and_save_event() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut seen_paths = Vec::new();
            let mut seen_auth = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req_text.lines().next().unwrap_or("").to_string();
                let has_auth = req_text
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-tok");
                seen_auth.push(has_auth);

                let resp_body = if first_line.contains("/v1/memories/context") {
                    seen_paths.push("/v1/memories/context".to_string());
                    r#"{"bundle":{"rendered_context":"Vani Korivi is on Teams."}}"#
                } else {
                    seen_paths.push("/v1/events".to_string());
                    r#"{"ok":true}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            (seen_paths, seen_auth)
        });

        let client = MemlayerClient::new(
            format!("http://{addr}"),
            Some("test-tok".into()),
            "saiva",
            "saiva-desktop",
            "sai",
        )
        .unwrap();

        let ctx = client.retrieve_context("s-1", "open Vani chat").await;
        assert_eq!(ctx.as_deref(), Some("Vani Korivi is on Teams."));

        let ev = MemlayerTurnEvent::new(
            "s-1",
            "open Vani chat",
            "opened chat",
            vec![json!({"detail": "click 100 200"})],
            Some("Microsoft Teams".into()),
            Some("Microsoft Teams".into()),
        );
        assert!(client.save_event(&ev).await);

        let (paths, auths) = server.await.unwrap();
        assert_eq!(paths, vec!["/v1/memories/context", "/v1/events"]);
        assert_eq!(auths, vec![true, true]);
    }

    #[tokio::test]
    async fn fail_open_on_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Accept connection and stall longer than client timeout.
        let _staller = tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        let client = MemlayerClient::with_timeout(
            format!("http://{addr}"),
            None,
            "saiva",
            "saiva-desktop",
            "sai",
            Duration::from_millis(120),
        )
        .unwrap();

        let ctx = client.retrieve_context("s-timeout", "hello").await;
        assert!(ctx.is_none());
    }
}
