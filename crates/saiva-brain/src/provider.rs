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
    let model = if binding.model().is_empty() {
        "gpt-4.1-mini"
    } else {
        binding.model()
    };
    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "system", "content": planner_system_prompt()},
            {"role": "user", "content": format!("{prompt}\n{screenshot_hint}")}
        ]
    });
    let mut req = client.post(format!("{base}/chat/completions")).json(&body);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(BrainError::Provider(format!(
            "planner HTTP {}",
            resp.status()
        )));
    }
    let stream = resp.bytes_stream().map(|chunk| {
        let bytes = chunk.map_err(|e| BrainError::Provider(e.to_string()))?;
        Ok(extract_sse_text(&bytes))
    });
    Ok(Box::pin(stream))
}

fn extract_sse_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
            if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                out.push_str(delta);
            }
        }
    }
    out
}

pub fn planner_system_prompt() -> &'static str {
    "You are SaiVa, a Windows desktop agent. Reply with one command per line.\n\
     Commands: click X Y, type \"...\", press KEY, scroll, drag, press #N, type #N \"...\",\n\
     open \"...\", say \"...\", done, guide circle/box/arrow/label/clear.\n\
     Start with the most useful command. End the turn with done."
}
