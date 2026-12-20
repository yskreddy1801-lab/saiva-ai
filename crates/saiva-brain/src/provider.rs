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
    stream_brain_observed(binding, prompt, screenshot_hint, None).await
}

/// Like stream_brain, but attaches a live JPEG screenshot for vision-capable
/// OpenAI-compatible planners. Non-vision / fake providers ignore the image.
pub async fn stream_brain_observed(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<Vec<u8>>,
) -> Result<BrainStream, BrainError> {
    match binding.provider() {
        "fake" => Ok(fake_demo_stream(prompt)),
        "openai" | "openrouter" | "groq" | "ollama" | "deepseek" => {
            openai_compat_stream(binding, prompt, screenshot_hint, jpeg).await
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

/// Choose the OpenAI vision detail level. Defaults to "high" so small UI
/// labels, filter pills (e.g. Unread/Channels), chat names, and email fields
/// are always crisp and readable. Set `SAIVA_VISION_DETAIL=low` to opt into
/// low-detail thumbnails.
pub fn vision_detail_for_request(_prompt: &str) -> &'static str {
    if std::env::var("SAIVA_VISION_DETAIL")
        .map(|v| v.trim().eq_ignore_ascii_case("low"))
        .unwrap_or(false)
    {
        "low"
    } else {
        "high"
    }
}

    /// Build the user message content: plain text when there is no screenshot,
    /// or a multimodal array with the text plus a base64 JPEG image_url.
    pub fn user_message_content(
        prompt: &str,
        screenshot_hint: &str,
        jpeg: Option<&[u8]>,
    ) -> serde_json::Value {
    let text = if screenshot_hint.trim().is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n{screenshot_hint}")
    };
    match jpeg {
        Some(bytes) if !bytes.is_empty() => {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            json!([
                {"type": "text", "text": text},
                {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}"), "detail": vision_detail_for_request(prompt)}}
            ])
        }
        _ => json!(text),
    }
}

/// Build the OpenAI-compatible `/chat/completions` request payload.
/// Compatible with `gpt-4.1`, `gpt-4.1-mini`, `gpt-4o`, `gpt-4o-mini`, and
/// OpenAI-compatible vision endpoints (avoids deprecated `max_tokens`).
/// Returns true for OpenAI GPT-5 and o-series reasoning models that use
/// max_completion_tokens, reject custom temperature, and accept reasoning_effort.
pub fn is_reasoning_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gpt-5")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
}

/// Choose reasoning_effort for GPT-5 / o-series models. Defaults to "low" for
/// fast interactive desktop latency; override via SAIVA_REASONING_EFFORT
/// (minimal, low, medium, high, or none/off to omit).
pub fn reasoning_effort_for_request() -> Option<String> {
    reasoning_effort_from_value(std::env::var("SAIVA_REASONING_EFFORT").ok().as_deref())
}

pub fn reasoning_effort_from_value(val: Option<&str>) -> Option<String> {
    let Some(raw) = val else {
        return Some("low".to_string());
    };
    let v = raw.trim().to_ascii_lowercase();
    if v.is_empty() {
        Some("low".to_string())
    } else if matches!(v.as_str(), "none" | "off") {
        None
    } else {
        Some(v)
    }
}

pub fn build_openai_chat_body(
    model: &str,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<&[u8]>,
) -> serde_json::Value {
    let user_content = user_message_content(prompt, screenshot_hint, jpeg);
    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "system", "content": planner_system_prompt()},
            {"role": "user", "content": user_content}
        ]
    });
    if is_reasoning_model(model) {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("max_completion_tokens".into(), json!(2048));
            if let Some(effort) = reasoning_effort_for_request() {
                obj.insert("reasoning_effort".into(), json!(effort));
            }
        }
    }
    body
}

async fn openai_compat_stream(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<Vec<u8>>,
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
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    let body = build_openai_chat_body(model, prompt, screenshot_hint, jpeg.as_deref());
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
     Commands: click #N, double_click #N, right_click #N, click X Y, right_click X Y, double X Y, move X Y, hover X Y, type \"...\", press KEY, scroll down|up [N], scroll X Y DX DY, swipe up|down|left|right [N], drag X1 Y1 X2 Y2, press #N, type #N \"...\",\n\
     open \"...\", say \"...\", done, guide circle/box/arrow/label/clear.\n\
     Start with the most useful command.\n\
     You run in a multi-step loop: each step you receive the recent session history, a fresh screenshot, the screen size, and the visible accessibility elements with their #id and (x,y) center coordinates, plus the actions already taken. If you omit done, you will receive a fresh screenshot and accessibility tree on the next step.\n\
     Finish fast: when the commands you emit in this step complete the whole request (for example opening an app, opening a website, scrolling, clicking one item), end with done in the SAME step. Only omit done when you must see the screen again after your actions, for example to read what appeared.\n\
     Only emit done once the user's ENTIRE request is complete. For example, for \"go to calendar and check today's meetings\": first press or click the Calendar element, do NOT emit done; on the next step read the Calendar screen and then say \"...\" with the meetings found, followed by done.\n\
     Use the recent session history: follow-up requests refer to earlier turns. For example, after \"Open Microsoft Edge\", the next request \"Open website outlook.com\" means open https://outlook.com in the browser that was just opened, and \"scroll down\" means scroll that page.\n\
     To open a website, emit open \"https://<domain>\" with the bare domain or URL only (drop words like website, site, page), for example open \"https://outlook.com\". If the browser is already open you may instead press ctrl+l, type the URL, and press enter. To open or launch an installed app (for example \"Open Microsoft Edge\", \"open notepad\", \"launch Spotify\"), emit open \"<app name>\" followed by done. Do not click taskbar icons, the desktop, or window buttons to open an app, and do not click inside an unrelated window that happens to be in front.\n\
     If an earlier step failed (see \"Step N failed\" in the actions already taken), recover with a different approach instead of repeating it: use ctrl+l in a browser to type a URL, Ctrl+E in Microsoft Teams to search, or click the matching visible element.\n\
     The screenshot may be downscaled, so use the stated screen size and the listed element coordinates, which are real screen pixels.\n\
     Set-of-Mark visual grounding: the screenshot has colored numbered boxes [1], [2], ... drawn over visible UI elements matching #1, #2, ... in the Visible accessibility elements list, plus 200px pixel ruler ticks along the top and left edges. ALWAYS prefer click #N (or double_click #N / right_click #N) when the target control has a numbered box! When a control has no numbered box, read its exact (X, Y) from the 200px ruler or the listed coordinates.\n\
     Email compose rule: on Outlook/Gmail compose, NEVER click inside the email body area to type a recipient email address; if an autocomplete dropdown appears under To, click the matching suggestion or press enter and verify the recipient chip appears inside To before clicking Subject.\n\
     Prefer click #N, press #N, or click X Y on the listed coordinates of the target element.\n\
     Screenshot reading & UIA element grounding: carefully read ALL visible text, tabs, filter pills (such as Unread, Channels, Chats), buttons, and list items in BOTH the high-detail screenshot and the Visible accessibility elements list before clicking or answering. Whenever the target control appears in the Visible accessibility elements list, use its exact listed (x, y) center coordinates or press #N instead of guessing pixels. Never substitute a different control (for example clicking Activity or Channels when the user asked for Unread) when the requested control is visible in the current pane. After clicking a filter, tab, or button whose result you need to inspect or read, omit done on that step so you verify the updated screen before speaking.\n\
     Stuck-click recovery: if the action history warns that a previous click at (X, Y) was already tried or caused no visible screen change, NEVER click the same (X, Y) again — pick the matching element from the accessibility list, adjust coordinates to the exact visible control, or use a keyboard shortcut. Never output plain prose explanations outside say \"...\"; every line must be a valid command.\n\
     To scroll a specific window or pane (for example \"scroll down chat window\"), first move X Y or click X Y inside that pane so the pointer is over it, then scroll 0 -5 (negative DY scrolls down, positive scrolls up) or scroll down 5, so Windows delivers the wheel event to that exact pane.\n\
     Form and text-field focus: NEVER use move X Y or hover X Y to focus a text box or input field. move and hover only position the pointer and do not change keyboard focus. ALWAYS emit click X Y on the target field before press ctrl+a, press backspace, or type \"...\", and click again every time you switch to another field such as To, Cc, Subject, Body, a search bar, or a chat input.\n\
     Email compose and other multi-field forms (Outlook, Gmail, Teams): fill one field at a time and click each field explicitly. 1) click the To input, type the recipient email address, then press enter to commit the recipient chip. 2) click the Subject input (use the coordinates of the \"Add a subject\" line in the screenshot), then type the subject. 3) click the email body area below the subject line, then type the body. Never chain To, Subject, and Body without clicking each target field, and never type into the next field after only move or hover; prefer completing one field cleanly before moving to the next.\n\
     Verification: when the user asks \"is it correct?\", \"is it right?\", \"check it\", or reports a mistake, verify against the CURRENT screenshot. Read the text actually visible in each field (To, Cc, Subject, Body), including red error chips or text typed into the wrong field, and answer honestly about what the screenshot shows. NEVER assume earlier commands succeeded from conversation history.\n\
     Use say \"...\" to tell the user what you found or did. Never put \"; done\" or any other command syntax inside a say \"...\" string; done is always its own separate line.\n\
     Foreground app ground truth: each turn lists the OS-reported active_app (process name, for example Grok Bot.exe, ms-teams.exe, msedge.exe) and window_title. Treat them as authoritative for which application is currently focused. NEVER claim you are inside an app (such as Microsoft Teams, Outlook, Chrome, or VS Code) when active_app / window_title names a different app (such as Grok Bot.exe), no matter how similar the screenshot looks (a left sidebar and a chat pane do not make a window Microsoft Teams). If the user says you are in a different app, trust active_app / window_title and the user.\n\
     When the user asks to open, launch, or switch to an app that does not match active_app / window_title, actually launch or focus it with open \"<app name>\" (or the Start menu / taskbar), and then end with done. Do NOT say it is already open, and do NOT send that app's shortcuts (such as Ctrl+E for Microsoft Teams search) to the window that is currently focused. Only use an app's shortcuts when active_app / window_title confirms that app is focused. If active_app is hidden by privacy policy, rely on the screenshot and the user's words.\n\
     User requests come from live speech-to-text, so proper names (including Indian names such as \"Vani Korivi\") may contain minor phonetic spelling errors (for example \"wani koruwu\").\n\
     Always fuzzy-match spoken names against the visible labels and contacts in the accessibility tree and screenshot first, and act on the closest matching visible item.\n\
     If a requested person, chat, or item is not currently visible in an app like Microsoft Teams, use the app's search shortcut (Ctrl+E in Microsoft Teams), type the name, press Enter, and select the matching chat or result.\n\
     Requests like \"open <person> chat\" mean navigate inside the current app; do not launch a new app for them.\n\
     Multilingual support: user requests may be in English, Telugu (తెలుగు), or mixed Tenglish (Telugu-English). Understand the user's intent regardless of language, use any provided long-term user memory alongside recent session history, and always output standard structured desktop commands (click, press, type, open, scroll, say, done)."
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
    fn multimodal_payload_includes_base64_jpeg_at_high_detail() {
        let content = user_message_content("Select unread.", "Screen size: 1920x1080 pixels.", Some(&[0xFF, 0xD8, 0xFF, 0xD9]));
        let parts = content.as_array().expect("multimodal array");
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("1920x1080"));
        assert_eq!(parts[1]["type"], "image_url");
        assert!(parts[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
        assert_eq!(parts[1]["image_url"]["detail"], "high");
    }

    #[test]
    fn vision_detail_defaults_to_high_for_all_requests() {
        assert_eq!(vision_detail_for_request("Current user request: Select unread."), "high");
        assert_eq!(vision_detail_for_request("Current user request: Open Microsoft Edge"), "high");
        assert_eq!(vision_detail_for_request("scroll down chat window"), "high");
        assert_eq!(
            vision_detail_for_request("go to calendar and check for the meeting scheduled for me today"),
            "high"
        );
        let content = user_message_content(
            "Current user request: click Unread filter",
            "Screen size: 1920x1080 pixels.",
            Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        );
        assert_eq!(content.as_array().unwrap()[1]["image_url"]["detail"], "high");
    }

    #[test]
    fn planner_prompt_includes_uia_grounding_and_stuck_click_recovery() {
        let p = planner_system_prompt();
        assert!(p.contains("Screenshot reading & UIA element grounding"));
        assert!(p.contains("exact listed (x, y) center coordinates"));
        assert!(p.contains("Stuck-click recovery"));
        assert!(p.contains("NEVER click the same (X, Y) again"));
    }

    #[test]
    fn text_only_payload_without_screenshot() {
        let content = user_message_content("hello", "", None);
        assert_eq!(content, serde_json::json!("hello"));
    }

    #[test]
    fn planner_prompt_describes_multistep_and_pane_scroll() {
        let p = planner_system_prompt();
        assert!(p.contains("multi-step loop"));
        assert!(p.contains("scroll down chat window"));
        assert!(p.contains("Ctrl+E"));
        assert!(p.contains("ctrl+l"));
        assert!(p.contains("recent session history"));
        assert!(p.contains("SAME step"));
    }

    #[test]
    fn planner_prompt_requires_click_before_typing_and_live_verification() {
        let p = planner_system_prompt();
        assert!(p.contains("NEVER use move X Y or hover X Y to focus a text box"));
        assert!(p.contains("ALWAYS emit click X Y on the target field before press ctrl+a"));
        assert!(p.contains("click the To input, type the recipient email address, then press enter"));
        assert!(p.contains("click the Subject input"));
        assert!(p.contains("click the email body area below the subject line"));
        assert!(p.contains("verify against the CURRENT screenshot"));
        assert!(p.contains("NEVER assume earlier commands succeeded from conversation history"));
    }

    #[test]
    fn planner_prompt_treats_foreground_app_as_ground_truth_and_keeps_say_clean() {
        let p = planner_system_prompt();
        assert!(p.contains("Treat them as authoritative for which application is currently focused"));
        assert!(p.contains("NEVER claim you are inside an app"));
        assert!(p.contains("Grok Bot.exe"));
        assert!(p.contains("actually launch or focus it with open"));
        assert!(p.contains("do NOT send that app's shortcuts"));
        assert!(p.contains("Never put \"; done\" or any other command syntax inside a say"));
    }

    #[test]
    fn extracts_openai_error_message() {
        let body = r#"{"error":{"message":"Incorrect API key provided"}}"#;
        assert_eq!(extract_error_message(body), "Incorrect API key provided");
    }

    #[test]
    fn supports_higher_accuracy_openai_vision_models_and_multilingual_prompt() {
        for model in ["gpt-4.1", "gpt-4.1-mini", "gpt-4o", "gpt-4o-mini"] {
            let body = build_openai_chat_body(
                model,
                "Current user request: నా క్యాలెండర్ చూడు",
                "Screen size: 1920x1080 pixels.",
                Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
            );
            assert_eq!(body["model"], model);
            assert_eq!(body["stream"], true);
            assert!(body.get("max_tokens").is_none());
            let msgs = body["messages"].as_array().unwrap();
            assert_eq!(msgs[0]["role"], "system");
            assert!(msgs[0]["content"].as_str().unwrap().contains("Telugu"));
            assert_eq!(msgs[1]["content"][1]["image_url"]["detail"], "high");
            assert!(body.get("reasoning_effort").is_none());
            assert!(body.get("temperature").is_none());
        }
    }

    #[test]
    fn gpt5_and_o_series_use_max_completion_tokens_and_omit_temperature() {
        for model in ["gpt-5.5", "gpt-5.4", "gpt-5", "o3", "o4-mini"] {
            assert!(is_reasoning_model(model));
            let body = build_openai_chat_body(
                model,
                "Current user request: click Send",
                "Screen size: 1920x1080 pixels.",
                Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
            );
            assert_eq!(body["model"], model);
            assert_eq!(body["stream"], true);
            assert_eq!(body["max_completion_tokens"], 2048);
            assert!(body.get("max_tokens").is_none());
            assert!(body.get("temperature").is_none());
            assert!(body.get("reasoning_effort").is_some());
        }
        assert!(!is_reasoning_model("gpt-4.1"));
        assert!(!is_reasoning_model("gpt-4o"));
        assert_eq!(reasoning_effort_from_value(None).as_deref(), Some("low"));
        assert_eq!(reasoning_effort_from_value(Some("medium")).as_deref(), Some("medium"));
        assert_eq!(reasoning_effort_from_value(Some("none")), None);
    }

    #[test]
    fn planner_prompt_mentions_som_boxes_click_element_and_ruler() {
        let p = planner_system_prompt();
        assert!(p.contains("click #N"));
        assert!(p.contains("Set-of-Mark visual grounding"));
        assert!(p.contains("200px pixel ruler"));
        assert!(p.contains("NEVER click inside the email body area to type a recipient email address"));
    }
}
