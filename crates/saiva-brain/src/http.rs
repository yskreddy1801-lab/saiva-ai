//! Shared HTTP timeouts, bounded retries, and cancellation helpers.
//!
//! Planner and STT POSTs may retry transient 429/5xx and connect failures.
//! Desktop actions are never retried here.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::BrainError;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const PLANNER_TIMEOUT: Duration = Duration::from_secs(60);
pub const STT_TIMEOUT: Duration = Duration::from_secs(30);
pub const CUA_TIMEOUT: Duration = Duration::from_secs(90);
pub const MAX_HTTP_ATTEMPTS: u32 = 3;

/// True for status codes that are safe to retry on idempotent model/STT POSTs.
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

pub fn is_retryable_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

/// Exponential backoff with bounded jitter. `attempt` is 0-based.
pub fn retry_delay(attempt: u32, jitter_ms: u64) -> Duration {
    let base = 100u64.saturating_mul(1u64 << attempt.min(4));
    Duration::from_millis(base + jitter_ms.min(80))
}

pub fn jitter_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_millis()) % 50)
        .unwrap_or(0)
}

pub fn planner_client() -> Result<reqwest::Client, BrainError> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(PLANNER_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_keepalive(Duration::from_secs(15))
        .build()
        .map_err(|e| BrainError::Provider(e.to_string()))
}

pub fn stt_client(https_only: bool, no_proxy: bool) -> Result<reqwest::Client, BrainError> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(STT_TIMEOUT);
    if https_only {
        builder = builder.https_only(true);
    }
    if no_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| BrainError::Provider(e.to_string()))
}

/// Retry `send` on transient failures. The factory rebuilds the request because
/// bodies such as multipart forms are consumed by `send`.
pub async fn send_with_retry<F>(mut factory: F) -> Result<reqwest::Response, BrainError>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let mut last_err = None;
    for attempt in 0..MAX_HTTP_ATTEMPTS {
        match factory().send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if is_retryable_status(status) && attempt + 1 < MAX_HTTP_ATTEMPTS {
                    tokio::time::sleep(retry_delay(attempt, jitter_ms())).await;
                    continue;
                }
                return Ok(resp);
            }
            Err(err) => {
                let retry = is_retryable_error(&err) && attempt + 1 < MAX_HTTP_ATTEMPTS;
                last_err = Some(err);
                if retry {
                    tokio::time::sleep(retry_delay(attempt, jitter_ms())).await;
                    continue;
                }
                break;
            }
        }
    }
    Err(BrainError::Provider(format!(
        "HTTP request failed after {MAX_HTTP_ATTEMPTS} attempts: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "retryable status".into())
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn retry_policy_covers_transient_statuses_only() {
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(401));
        assert!(!is_retryable_status(404));
        let d0 = retry_delay(0, 10);
        let d1 = retry_delay(1, 10);
        assert!(d1 > d0);
        assert_eq!(MAX_HTTP_ATTEMPTS, 3);
    }

    async fn serve_script(script: Vec<(u16, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (status, body) in script {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn retries_503_then_succeeds() {
        let url = serve_script(vec![(503, "no"), (200, "ok")]).await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let resp = send_with_retry(|| client.get(&url)).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.text().await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn does_not_retry_http_400() {
        let hits = Arc::new(AtomicU32::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits2 = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                hits2.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let body = "nope";
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/");
        let resp = send_with_retry(|| client.get(&url)).await.unwrap();
        assert_eq!(resp.status().as_u16(), 400);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn hanging_request_times_out_and_can_be_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(150))
            .build()
            .unwrap();
        let url = format!("http://{addr}/");
        let started = std::time::Instant::now();
        let timed = client.get(&url).send().await;
        assert!(timed.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let url = format!("http://{addr}/");
        let client = reqwest::Client::new();
        let fut = client.get(&url).send();
        let cancelled = tokio::time::timeout(Duration::from_millis(80), fut).await;
        assert!(
            cancelled.is_err(),
            "dropping/cancelling the future must return promptly"
        );
    }
}
