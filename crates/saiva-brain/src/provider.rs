use std::time::Duration;

use async_trait_placeholder::AsyncStream;
use futures_util::stream::{self, StreamExt};
use serde_json::json;

use crate::error::BrainError;
use crate::roles::RoleBinding;

/// Token/line stream from a planner. Chunks may split mid-line.
pub type BrainStream = AsyncStream<Result<String, BrainError>>;

mod async_trait_placeholder {
    use std::pin::Pin;

    use futures_util::Stream;

    pub type AsyncStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;
}

pub async fn stream_brain(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
) -> Result<BrainStream, BrainError> {
    match binding.provider() {
        "fake" => Ok(fake_demo_stream(prompt)),
        "openai" | "openrouter" | "groq" | "ollama" | "deepseek" => {
            openai_compat_stream(binding, prompt, screenshot_hint).await
        }
        other => Err(BrainError::UnknownBinding(other.into())),
    }
}

fn fake_demo_stream(prompt: &str) -> BrainStream {
    let instant = saiva_core::instant_command(prompt);
    let lines = if let Some(cmd) = instant {
        vec![
            format!("{}\n", command_to_line(&cmd)),
            "done \"instant\"\n".into(),
        ]
    } else {
        vec![
            "say \"Planning a dry run.\"\n".into(),
            "guide circle 120 80 24\n".into(),
            "click 120 80\n".into(),
            "done \"demo\"\n".into(),
        ]
    };
    Box::pin(stream::iter(lines.into_iter().map(Ok)))
}

fn command_to_line(cmd: &saiva_protocol::Command) -> String {
    cmd.summary()
}

async fn openai_compat_stream(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
) -> Result<BrainStream, BrainError> {
    let key_env = match binding.provider() {
        "openrouter" => "OPENROUTER_API_KEY",
        "groq" => "GROQ_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "ollama" => "",
        _ => "OPENAI_API_KEY",
    };
    let base = match binding.provider() {
        "openrouter" => "https://openrouter.ai/api/v1",
        "groq" => "https://api.groq.com/openai/v1",
        "deepseek" => "https://api.deepseek.com",
        "ollama" => "http://127.0.0.1:11434/v1",
        _ => "https://api.openai.com/v1",
    };
    let api_key = if key_env.is_empty() {
        String::new()
    } else {
        std::env::var(key_env).unwrap_or_default()
    };
    if !key_env.is_empty() && api_key.trim().is_empty() {
        return Err(BrainError::Provider(format!(
            "{key_env} is not set; set it in your environment or run Launch-SaiVa.ps1"
        )));
    }
    let model = if binding.model().is_empty() {
        "gpt-4o-mini"
    } else {
        binding.model()
    };
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    let user_content = if screenshot_hint.trim().is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n{screenshot_hint}")
    };
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "system", "content": planner_system_prompt()},
            {"role": "user", "content": user_content}
        ]
    });
    let mut req = client.post(format!("{base}/chat/completions")).json(&body);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| BrainError::Provider(format!("{} request failed: {e}", binding.provider())))?;
    let status = resp.status();
    if !status.is_success() {
        let body_text = resp.text().await.unwrap_or_default();
        let detail = extract_error_message(&body_text);
        return Err(BrainError::Provider(format!(
            "{} API error (HTTP {status}): {detail}",
            binding.provider()
        )));
    }
    // Buffer incoming bytes across chunk boundaries so split SSE frames never drop tokens.
    let bytes_stream = resp.bytes_stream();
    let stream = stream::unfold(
        (bytes_stream, String::new(), false),
        |(mut inner, mut buf, done)| async move {
            if done {
                return None;
            }
            loop {
                match inner.next().await {
                    Some(Ok(chunk)) => {
                        buf.push_str(&String::from_utf8_lossy(&chunk));
                        let extracted = drain_complete_sse_lines(&mut buf);
                        if !extracted.is_empty() {
                            return Some((Ok(extracted), (inner, buf, false)));
                        }
                    }
                    Some(Err(e)) => {
                        return Some((Err(BrainError::Provider(e.to_string())), (inner, buf, true)));
                    }
                    None => {
                        let tail = parse_sse_line(buf.trim());
                        if !tail.is_empty() {
                            return Some((Ok(tail), (inner, String::new(), true)));
                        }
                        return None;
                    }
                }
            }
        },
    );
    Ok(Box::pin(stream))
}

fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = v["error"]["message"].as_str() {
            return msg.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty response".into()
    } else {
        trimmed.chars().take(160).collect()
    }
}

fn drain_complete_sse_lines(buf: &mut String) -> String {
    let mut out = String::new();
    while let Some(pos) = buf.find('\n') {
        let line = buf[..pos].trim().to_string();
        buf.drain(..=pos);
        out.push_str(&parse_sse_line(&line));
    }
    out
}

fn parse_sse_line(line: &str) -> String {
    let Some(data) = line.strip_prefix("data:") else {
        return String::new();
    };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return String::new();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
        if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
            return delta.to_string();
        }
    }
    String::new()
}

pub fn planner_system_prompt() -> &'static str {
    "You are SaiVa, a Windows desktop agent. Reply with one command per line.\n\
     Commands: click X Y, type \"...\", press KEY, scroll, drag, press #N, type #N \"...\",\n\
     open \"...\", say \"...\", done, guide circle/box/arrow/label/clear.\n\
     Start with the most useful command. End the turn with done.\n\
     User requests come from live speech-to-text, so proper names (including Indian names such as \"Vani Korivi\") may contain minor phonetic spelling errors (for example \"wani koruwu\").\n\
     Always fuzzy-match spoken names against the visible labels and contacts in the accessibility tree and on screen first, and act on the closest matching visible item.\n\
     If a requested person, chat, or item is not currently visible in an app like Microsoft Teams, use the app's search shortcut (Ctrl+E in Microsoft Teams), type the name, press Enter, and select the matching chat or result.\n\
     Requests like \"open <person> chat\" mean navigate inside the current app; do not launch a new app for them. Use press #N to activate a listed element when its #N id is known."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_buffer_handles_split_chunks() {
        let mut buf = String::new();
        buf.push_str("data: {\"choices\":[{\"delta\":{\"con");
        assert_eq!(drain_complete_sse_lines(&mut buf), "");
        buf.push_str("tent\":\"say \\\"hi\\\"\\n\"}}]}\ndata: [DONE]\n");
        assert_eq!(drain_complete_sse_lines(&mut buf), "say \"hi\"\n");
    }

    #[test]
    fn extracts_openai_error_message() {
        let body = r#"{"error":{"message":"Incorrect API key provided"}}"#;
        assert_eq!(extract_error_message(body), "Incorrect API key provided");
    }
}
