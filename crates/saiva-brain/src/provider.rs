use async_trait_placeholder::AsyncStream;
use futures_util::stream::{self, StreamExt};
use serde_json::json;

use crate::error::BrainError;
use crate::roles::RoleBinding;

/// One pooled client, so each planner step reuses the TLS connection instead of
/// opening a new one. Idle connections are dropped early in case a router has
/// silently closed them.
fn http_client() -> Result<reqwest::Client, BrainError> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = crate::http::planner_client()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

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
    let mut state = CuaTurnState::default();
    stream_brain_observed_with_cua_state(binding, prompt, screenshot_hint, jpeg, &mut state).await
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
/// Gemini's OpenAI-compat image example uses `image_url.url` data URIs and does
/// not document OpenAI's `detail` field. Omit `detail` for Gemini models.
pub fn user_message_content(
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<&[u8]>,
) -> serde_json::Value {
    user_message_content_for_model(prompt, screenshot_hint, jpeg, None)
}

pub fn user_message_content_for_model(
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<&[u8]>,
    model: Option<&str>,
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
            let mut image_url = json!({"url": format!("data:image/jpeg;base64,{b64}")});
            if !model.is_some_and(is_gemini_model) {
                image_url["detail"] = json!(vision_detail_for_request(prompt));
            }
            json!([
                {"type": "text", "text": text},
                {"type": "image_url", "image_url": image_url}
            ])
        }
        _ => json!(text),
    }
}

pub fn is_gemini_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gemini-") || m.starts_with("models/gemini-")
}

/// Build the OpenAI-compatible `/chat/completions` request payload.
/// Compatible with `gpt-4.1`, `gpt-4.1-mini`, `gpt-4o`, `gpt-4o-mini`, and
/// OpenAI-compatible vision endpoints (avoids deprecated `max_tokens`).
/// Returns true for OpenAI GPT-5 and o-series reasoning models that use
/// max_completion_tokens, reject custom temperature, and accept reasoning_effort.
pub fn is_reasoning_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gpt-5") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4")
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
    let user_content = if is_gemini_model(model) {
        user_message_content_for_model(prompt, screenshot_hint, jpeg, Some(model))
    } else {
        user_message_content(prompt, screenshot_hint, jpeg)
    };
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
    let app = crate::config::AppConfig::load_effective();
    let provider = binding.provider();
    let key_env = crate::setup::default_key_env(provider);
    let base = crate::setup::resolve_base_url(provider, &app);
    if base.is_empty() {
        return Err(BrainError::Provider(format!(
            "{provider} base_url is not set; run saiva setup or edit config.toml"
        )));
    }
    let mut api_key = if key_env.is_empty() {
        String::new()
    } else {
        crate::setup::resolve_runtime_api_key(provider, &app).unwrap_or_default()
    };
    if !key_env.is_empty() && api_key.trim().is_empty() {
        return Err(BrainError::Provider(format!(
            "{key_env} is not set; set it in your environment, save it with saiva setup, or run Launch-SaiVa.ps1"
        )));
    }
    let model = if binding.model().is_empty() {
        crate::setup::preset_by_id(provider)
            .map(|p| p.default_model)
            .unwrap_or("gpt-6-luna")
    } else {
        binding.model()
    };
    let client = http_client()?;
    let body = build_openai_chat_body(model, prompt, screenshot_hint, jpeg.as_deref());
    let url = crate::setup::chat_completions_url(&base);
    let trimmed = api_key.trim().to_string();
    crate::setup::wipe_secret(&mut api_key);
    let resp = crate::http::send_with_retry(|| {
        let mut req = client
            .post(&url)
            .timeout(crate::http::PLANNER_TIMEOUT)
            .json(&body);
        if !trimmed.is_empty() {
            req = req.bearer_auth(&trimmed);
        }
        req
    })
    .await
    .map_err(|e| BrainError::Provider(format!("{} request failed: {e}", binding.provider())))?;
    let mut trimmed = trimmed;
    crate::setup::wipe_secret(&mut trimmed);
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
                        return Some((
                            Err(BrainError::Provider(e.to_string())),
                            (inner, buf, true),
                        ));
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
        if let Some(msg) = v["message"].as_str() {
            return msg.to_string();
        }
        if let Some(first) = v.as_array().and_then(|arr| arr.first()) {
            if let Some(msg) = first["error"]["message"].as_str() {
                return msg.to_string();
            }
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
        // Some OpenAI-compat servers, including Gemini, may emit content as
        // an array of typed parts instead of a bare string.
        if let Some(parts) = v["choices"][0]["delta"]["content"].as_array() {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.as_str() {
                    out.push_str(text);
                } else if let Some(text) = part["text"].as_str() {
                    out.push_str(text);
                }
            }
            return out;
        }
    }
    String::new()
}

pub fn planner_system_prompt() -> &'static str {
    "You are SaiVa, a Windows desktop agent. Reply with one command per line.\n\
     Commands: click #N, double_click #N, right_click #N, click X Y, right_click X Y, double X Y, move X Y, hover X Y, type \"...\", press KEY, scroll down|up [N], scroll X Y DX DY, swipe up|down|left|right [N], drag X1 Y1 X2 Y2, press #N, type #N \"...\",\n\
     open \"...\", open \"https://...\" in \"Browser\", say \"...\", done, guide circle/box/arrow/label/clear.\n\
     Start with the most useful command.\n\
     Short batches: you may emit up to 8 action lines that run in order before the next screenshot, for example click on a search box, type \"query\", press enter. Batch only steps whose targets you can already see. Stop and observe (omit done, emit nothing further) before clicking anything that will only appear after an earlier action, such as search results, menus, dialogs or a newly loaded page. The batch stops at the first failed, blocked or unconfirmed action.\n\
     You run in a multi-step loop: each step you receive the recent session history, a fresh screenshot, the screen size, and the visible accessibility elements with their #id and (x,y) center coordinates, plus the actions already taken. If you omit done, you will receive a fresh screenshot and accessibility tree on the next step.\n\
     Finish fast: when the commands you emit in this step complete the whole request (for example opening an app, opening a website, scrolling, clicking one item), end with done in the SAME step. Only omit done when you must see the screen again after your actions, for example to read what appeared.\n\
     Only emit done once the user's ENTIRE request is complete. For example, for \"go to calendar and check today's meetings\": first press or click the Calendar element, do NOT emit done; on the next step read the Calendar screen and then say \"...\" with the meetings found, followed by done.\n\
     Use the recent session history: follow-up requests refer to earlier turns. For example, after \"Open Microsoft Edge\", the next request \"Open website outlook.com\" means open https://outlook.com in the browser that was just opened, and \"scroll down\" means scroll that page.\n\
     To open a website, emit open \"https://<domain>\" with the bare domain or URL only (drop words like website, site, page), for example open \"https://outlook.com\". Bare open \"https://...\" always opens the OS default browser, which may not be Chrome or the currently focused browser. Whenever the user names a specific browser (for example \"on Chrome\", \"in Edge\", \"in Firefox\", \"in Brave\"), use the browser-targeted form open \"https://...\" in \"<browser>\", never bare open \"https://...\". Example: if Chrome is focused and the user says \"Okay. On Chrome open uh YouTube.\", emit open \"https://youtube.com\" in \"Google Chrome\". If that named browser is already focused, you may instead navigate via its address bar with press ctrl+l, type the URL, and press enter. If a browser is already focused and the user asks to open a site there, target that browser instead of bare open. To open or launch an installed app (for example \"Open Microsoft Edge\", \"open notepad\", \"launch Spotify\"), emit open \"<app name>\" followed by done. Do not click taskbar icons, the desktop, or window buttons to open an app, and do not click inside an unrelated window that happens to be in front.\n\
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

/// Set SAIVA_USE_CUA=1 (or true/yes/on) to route `openai:<model>` through
/// OpenAI's native Responses API `computer` tool (`/v1/responses`).
/// You can also select it directly via `SAIVA_BRAIN=openai-cua:gpt-5.4`.
pub const ENV_USE_CUA: &str = "SAIVA_USE_CUA";

pub fn use_cua_from_value(val: Option<&str>) -> bool {
    val.map(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
    .unwrap_or(false)
}

pub fn use_cua_from_env() -> bool {
    use_cua_from_value(std::env::var(ENV_USE_CUA).ok().as_deref())
}

/// Returns true when the brain spec targets OpenAI's native Computer Use API.
pub fn is_cua_brain_spec(spec: &str) -> bool {
    let provider = spec
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    provider == "openai-cua" || (provider == "openai" && use_cua_from_env())
}

fn cua_system_instructions() -> &'static str {
    "You are SaiVa, a precise Windows 11 desktop automation agent operating through the computer tool. The screenshot is captured at full native physical desktop resolution (1:1 screen pixels, unstretched). Ground-truth app & window position rule: the prompt includes OS-reported Active foreground app, Active window title, and Visible windows with exact physical bounds (left,top)-(right,bottom). ALWAYS verify the target app, window bounds, and exact visual control position on the fresh screenshot BEFORE clicking; never guess taskbar or button positions from memory. If the target app is not focused or is behind another window, bring it to front first (click its exact visible taskbar icon or use Win/Alt+Tab) and verify it is focused before clicking inside it. NEVER confuse Grok Bot.exe with Microsoft Teams or Outlook, and never claim you are inside an app that does not match active_app. Multilingual rule: the user speaks English, Telugu (తెలుగు), or mixed Tenglish (including Romanized Telugu commands such as 'Chrome open cheyyi', 'tabs close chesey'). Understand English and Telugu commands and reply in the user's language. Anti-gibberish rule: NEVER type an unrecognized, nonsensical, or garbled voice transcript into any application. Even when a transcript ends with 'type ...' or 'టైప్ చేయి', check whether the dictated payload actually makes sense in context: if the payload looks like a nonsensical or phonetically misheard phrase (for example on a typing-test page, form, or search box it does not match the visible text to copy and is not a plausible dictation), do NOT call the computer tool and briefly ask the user to confirm or repeat instead of typing it verbatim. Click-then-type completion rule: when the user asks to type or write text ('type ...', 'టైప్ చేయి', 'ఇది టైప్ చేయి'), clicking a text box to focus it is NEVER completion; you MUST actually type the requested text after focusing it and verify on the next screenshot that the text appeared before finishing. Email compose accuracy (Outlook / Gmail / Teams): always click directly inside the target text field BEFORE typing. Fill one field at a time in order: click the To input -> type the email address -> press Enter -> click the Subject input -> type the subject -> click the email body area below Subject -> type the body -> click Send only when asked to send. NEVER click inside the body to type a recipient address. Use the computer tool for all UI actions. Short batching: one computer call may hold up to 8 actions when every target is already visible (for example click a search box, type the query, press Enter). Stop the batch before clicking anything that only appears after an earlier action, such as search results, menus, dialogs or a newly loaded page. If the history reports preflight_failed, a readback mismatch or a halted batch, look at the fresh screenshot before repeating anything. When the user's request is completely finished, or when answering a question about what is on screen without needing any UI action, respond with a brief plain-text spoken answer (no markdown, no code) and do NOT call the computer tool."
}

/// Build the OpenAI Responses API (`/v1/responses`) request body for native
/// Computer Use (`tools: [{ "type": "computer" }]`) with `detail: "original"`.
pub fn build_openai_cua_body(
    model: &str,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<&[u8]>,
) -> serde_json::Value {
    let text = if screenshot_hint.trim().is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n{screenshot_hint}")
    };
    let mut content = vec![json!({
        "type": "input_text",
        "text": text
    })];
    if let Some(bytes) = jpeg.filter(|b| !b.is_empty()) {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        content.push(json!({
            "type": "input_image",
            "image_url": format!("data:image/jpeg;base64,{b64}"),
            "detail": "original"
        }));
    }
    let mut body = json!({
        "model": model,
        "tools": [{"type": "computer"}],
        "instructions": cua_system_instructions(),
        "input": [
            {
                "role": "user",
                "content": content
            }
        ],
        "max_output_tokens": 1024
    });
    if let Some(effort) = reasoning_effort_for_request() {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("reasoning".into(), json!({ "effort": effort }));
        }
    }
    body
}

fn escape_dsl_quoted(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ")
}

fn normalize_cua_key(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "control_l" | "control_r" => "ctrl".into(),
        "alt" | "alt_l" | "alt_r" | "option" => "alt".into(),
        "shift" | "shift_l" | "shift_r" => "shift".into(),
        "cmd" | "command" | "meta" | "super" | "super_l" | "win" | "windows" => "win".into(),
        "return" | "enter" | "kp_enter" => "enter".into(),
        "esc" | "escape" => "escape".into(),
        "backspace" | "back" => "backspace".into(),
        "del" | "delete" => "delete".into(),
        "tab" => "tab".into(),
        "space" | " " => "space".into(),
        "arrowup" | "up" => "up".into(),
        "arrowdown" | "down" => "down".into(),
        "arrowleft" | "left" => "left".into(),
        "arrowright" | "right" => "right".into(),
        "pageup" | "page_up" | "prior" => "pageup".into(),
        "pagedown" | "page_down" | "next" => "pagedown".into(),
        "home" => "home".into(),
        "end" => "end".into(),
        other => other.to_string(),
    }
}

fn cua_scroll_pixels_to_notches(px: i64) -> i32 {
    if px == 0 {
        return 0;
    }
    let mag = ((px.abs() + 99) / 100).clamp(1, 10) as i32;
    if px > 0 {
        mag
    } else {
        -mag
    }
}

fn translate_cua_action(action: &serde_json::Value) -> Option<String> {
    let kind = action.get("type")?.as_str()?.trim();
    match kind {
        "click" => {
            let x = action.get("x")?.as_i64()? as i32;
            let y = action.get("y")?.as_i64()? as i32;
            let btn = action
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left")
                .trim()
                .to_ascii_lowercase();
            match btn.as_str() {
                "right" => Some(format!("right_click {x} {y}")),
                "middle" | "wheel" => Some(format!("click {x} {y} middle")),
                _ => Some(format!("click {x} {y}")),
            }
        }
        "double_click" => {
            let x = action.get("x")?.as_i64()? as i32;
            let y = action.get("y")?.as_i64()? as i32;
            Some(format!("double_click {x} {y}"))
        }
        "move" => {
            let x = action.get("x")?.as_i64()? as i32;
            let y = action.get("y")?.as_i64()? as i32;
            Some(format!("move {x} {y}"))
        }
        "scroll" => {
            let x = action.get("x").and_then(|v| v.as_i64()).unwrap_or(960) as i32;
            let y = action.get("y").and_then(|v| v.as_i64()).unwrap_or(540) as i32;
            let sx = action.get("scroll_x").and_then(|v| v.as_i64()).unwrap_or(0);
            let sy = action.get("scroll_y").and_then(|v| v.as_i64()).unwrap_or(0);
            let dx = cua_scroll_pixels_to_notches(sx);
            // OpenAI CUA uses positive scroll_y = scroll down; SaiVa uses negative dy = scroll down.
            let dy = -cua_scroll_pixels_to_notches(sy);
            Some(format!("scroll {x} {y} {dx} {dy}"))
        }
        "type" => {
            let text = action.get("text")?.as_str()?;
            Some(format!("type \"{}\"", escape_dsl_quoted(text)))
        }
        "keypress" => {
            let keys: Vec<String> = action
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|k| k.as_str())
                        .map(normalize_cua_key)
                        .filter(|k| !k.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if keys.is_empty() {
                None
            } else {
                Some(format!("press {}", keys.join("+")))
            }
        }
        "drag" => {
            let path = action.get("path")?.as_array()?;
            let first = path.first()?;
            let last = path.last()?;
            let x1 = first.get("x")?.as_i64()? as i32;
            let y1 = first.get("y")?.as_i64()? as i32;
            let x2 = last.get("x")?.as_i64()? as i32;
            let y2 = last.get("y")?.as_i64()? as i32;
            Some(format!("drag {x1} {y1} {x2} {y2}"))
        }
        "wait" => {
            let ms = action
                .get("ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(500)
                .clamp(50, 5000);
            Some(format!("wait {ms}"))
        }
        "screenshot" => Some("wait 150".into()),
        _ => None,
    }
}

/// Translate an OpenAI Responses API JSON payload (`/v1/responses`) containing
/// `computer_call` and/or `message` items into SaiVa DSL lines so every action
/// passes through SaiVa's policy engine, voice auth, audit log, calm guard,
/// smooth gestures, and visual HUD.
pub fn translate_cua_response_to_dsl(resp: &serde_json::Value) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut messages: Vec<String> = Vec::new();
    let mut had_actions = false;

    if let Some(outputs) = resp.get("output").and_then(|v| v.as_array()) {
        for item in outputs {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match kind {
                "computer_call" => {
                    if let Some(actions) = item.get("actions").and_then(|v| v.as_array()) {
                        for act in actions {
                            if let Some(line) = translate_cua_action(act) {
                                lines.push(format!("{line}\n"));
                                had_actions = true;
                            }
                        }
                    } else if let Some(act) = item.get("action") {
                        if let Some(line) = translate_cua_action(act) {
                            lines.push(format!("{line}\n"));
                            had_actions = true;
                        }
                    }
                }
                "message" => {
                    if let Some(parts) = item.get("content").and_then(|v| v.as_array()) {
                        for part in parts {
                            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                                let trimmed = text.trim();
                                if !trimmed.is_empty() {
                                    messages.push(trimmed.to_string());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if !messages.is_empty() {
        let joined = messages.join(" ");
        lines.push(format!("say \"{}\"\n", escape_dsl_quoted(&joined)));
    }
    if !had_actions {
        lines.push("done \"completed\"\n".into());
    }
    lines
}

/// Stateful per-turn tracking for OpenAI Responses API Computer Use
/// (`/v1/responses`), preserving `previous_response_id` and the pending
/// `computer_call` `call_id` across steps of a single user turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CuaTurnState {
    pub previous_response_id: Option<String>,
    pub pending_call_id: Option<String>,
}

/// Metadata extracted from one OpenAI `/v1/responses` payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CuaResponseInspection {
    pub response_id: Option<String>,
    pub call_id: Option<String>,
    pub has_computer_call: bool,
    pub is_screenshot_only: bool,
}

/// Inspect an OpenAI `/v1/responses` payload for `response_id`, `call_id`,
/// and whether its `computer_call` only requests a `screenshot`.
pub fn inspect_cua_response(resp: &serde_json::Value) -> CuaResponseInspection {
    let response_id = resp
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut call_id: Option<String> = None;
    let mut has_computer_call = false;
    let mut action_types: Vec<String> = Vec::new();

    if let Some(outputs) = resp.get("output").and_then(|v| v.as_array()) {
        for item in outputs {
            if item.get("type").and_then(|v| v.as_str()) == Some("computer_call") {
                has_computer_call = true;
                if let Some(cid) = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    call_id = Some(cid.to_string());
                }
                if let Some(actions) = item.get("actions").and_then(|v| v.as_array()) {
                    for act in actions {
                        if let Some(t) = act.get("type").and_then(|v| v.as_str()) {
                            action_types.push(t.trim().to_ascii_lowercase());
                        }
                    }
                } else if let Some(act) = item.get("action") {
                    if let Some(t) = act.get("type").and_then(|v| v.as_str()) {
                        action_types.push(t.trim().to_ascii_lowercase());
                    }
                }
            }
        }
    }

    let is_screenshot_only = has_computer_call
        && !action_types.is_empty()
        && action_types.iter().all(|t| t == "screenshot");

    CuaResponseInspection {
        response_id,
        call_id,
        has_computer_call,
        is_screenshot_only,
    }
}

/// Build the follow-up `/v1/responses` request body carrying a
/// `computer_call_output` (`computer_screenshot`, `detail: "original"`) linked
/// to `previous_response_id` and `call_id`.
pub fn build_openai_cua_output_body(
    model: &str,
    previous_response_id: &str,
    call_id: &str,
    jpeg: &[u8],
) -> serde_json::Value {
    build_openai_cua_output_body_with_note(model, previous_response_id, call_id, jpeg, None)
}

/// Build the follow-up Responses API request body carrying a
/// computer_call_output (computer_screenshot, detail: original) and an
/// optional updated OS ground-truth note (foreground app, visible window bounds,
/// and click-unchanged warnings) so step 2+ stays grounded to current window state.
pub fn build_openai_cua_output_body_with_note(
    model: &str,
    previous_response_id: &str,
    call_id: &str,
    jpeg: &[u8],
    state_note: Option<&str>,
) -> serde_json::Value {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
    let mut input = vec![json!({
        "type": "computer_call_output",
        "call_id": call_id,
        "output": {
            "type": "computer_screenshot",
            "image_url": format!("data:image/jpeg;base64,{b64}"),
            "detail": "original"
        }
    })];
    if let Some(note) = state_note.map(str::trim).filter(|s| !s.is_empty()) {
        input.push(json!({
            "role": "user",
            "content": [
                {
                    "type": "input_text",
                    "text": note
                }
            ]
        }));
    }
    let mut body = json!({
        "model": model,
        "previous_response_id": previous_response_id,
        "tools": [{"type": "computer"}],
        "instructions": cua_system_instructions(),
        "input": input,
        "max_output_tokens": 1024
    });
    if let Some(effort) = reasoning_effort_for_request() {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("reasoning".into(), json!({ "effort": effort }));
        }
    }
    body
}

fn compact_cua_step_note(prompt: &str, screenshot_hint: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        // Failures, halted batches and readback mismatches must reach the CUA model too.
        let outcome_problem = trimmed.starts_with("Step ")
            && (trimmed.contains(" failed: ") || trimmed.contains("[readback: MISMATCH"));
        if trimmed.starts_with("Foreground app (OS-reported")
            || trimmed.starts_with("Warning:")
            || outcome_problem
        {
            parts.push(trimmed.to_string());
        }
    }
    let mut in_windows = false;
    let mut win_lines: Vec<String> = Vec::new();
    for line in screenshot_hint.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Visible windows (") {
            in_windows = true;
            win_lines.push(trimmed.to_string());
            continue;
        }
        if in_windows {
            if trimmed.starts_with("Visible accessibility elements")
                || trimmed.starts_with('#')
                || trimmed.is_empty()
            {
                break;
            }
            win_lines.push(trimmed.to_string());
        }
    }
    if !win_lines.is_empty() {
        parts.push(win_lines.join("\n"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Like `stream_brain_observed`, but preserves `CuaTurnState` across steps of
/// a multi-step turn for OpenAI native Computer Use.
pub async fn stream_brain_observed_with_cua_state(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<Vec<u8>>,
    cua_state: &mut CuaTurnState,
) -> Result<BrainStream, BrainError> {
    match binding.provider() {
        "fake" => Ok(fake_demo_stream(prompt)),
        "openai-cua" => {
            openai_cua_stream_with_state(binding, prompt, screenshot_hint, jpeg, cua_state).await
        }
        "openai" if use_cua_from_env() => {
            openai_cua_stream_with_state(binding, prompt, screenshot_hint, jpeg, cua_state).await
        }
        "openai" | "openrouter" | "groq" | "ollama" | "deepseek" | "gemini" | "custom" => {
            openai_compat_stream(binding, prompt, screenshot_hint, jpeg).await
        }
        other => Err(BrainError::UnknownBinding(other.into())),
    }
}

async fn post_openai_responses(
    client: &reqwest::Client,
    api_key: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value, BrainError> {
    let resp = crate::http::send_with_retry(|| {
        client
            .post("https://api.openai.com/v1/responses")
            .timeout(crate::http::CUA_TIMEOUT)
            .bearer_auth(api_key.trim())
            .json(body)
    })
    .await
    .map_err(|e| BrainError::Provider(format!("openai-cua request failed: {e}")))?;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let detail = extract_error_message(&body_text);
        return Err(BrainError::Provider(format!(
            "openai-cua API error (HTTP {status}): {detail}"
        )));
    }
    serde_json::from_str(&body_text)
        .map_err(|e| BrainError::Provider(format!("openai-cua invalid JSON response: {e}")))
}

async fn openai_cua_stream_with_state(
    binding: &RoleBinding,
    prompt: &str,
    screenshot_hint: &str,
    jpeg: Option<Vec<u8>>,
    cua_state: &mut CuaTurnState,
) -> Result<BrainStream, BrainError> {
    let app = crate::config::AppConfig::load_effective();
    let mut api_key = crate::setup::resolve_runtime_api_key("openai", &app).unwrap_or_default();
    if api_key.trim().is_empty() {
        crate::setup::wipe_secret(&mut api_key);
        return Err(BrainError::Provider(
            "OPENAI_API_KEY is not set; set it in your environment, save it with saiva setup, or run Launch-SaiVa.ps1".into(),
        ));
    }
    let model = if binding.model().is_empty() {
        "gpt-5.4"
    } else {
        binding.model()
    };
    let client = http_client()?;

    let jpeg_bytes = jpeg.as_deref().filter(|b| !b.is_empty());

    // On step 2+, fulfill the previous step's computer_call with the fresh post-action
    // screenshot via computer_call_output + previous_response_id. If the continuation
    // fails (e.g. expired response ID), fall back cleanly to a fresh turn request.
    let mut parsed = if let (Some(prev_id), Some(call_id), Some(img)) = (
        cua_state.previous_response_id.as_deref(),
        cua_state.pending_call_id.as_deref(),
        jpeg_bytes,
    ) {
        let step_note = compact_cua_step_note(prompt, screenshot_hint);
        let follow_body = build_openai_cua_output_body_with_note(
            model,
            prev_id,
            call_id,
            img,
            step_note.as_deref(),
        );
        match post_openai_responses(&client, &api_key, &follow_body).await {
            Ok(val) => val,
            Err(_) => {
                *cua_state = CuaTurnState::default();
                let fresh = build_openai_cua_body(model, prompt, screenshot_hint, jpeg_bytes);
                post_openai_responses(&client, &api_key, &fresh).await?
            }
        }
    } else {
        let fresh = build_openai_cua_body(model, prompt, screenshot_hint, jpeg_bytes);
        post_openai_responses(&client, &api_key, &fresh).await?
    };

    // Auto-fulfill screenshot-only computer_calls immediately using the current
    // screenshot so turn 1 returns real desktop actions instead of ending after wait 150.
    let mut insp = inspect_cua_response(&parsed);
    let mut auto_rounds = 0usize;
    while insp.is_screenshot_only && auto_rounds < 2 {
        let (Some(resp_id), Some(call_id), Some(img)) = (
            insp.response_id.as_deref(),
            insp.call_id.as_deref(),
            jpeg_bytes,
        ) else {
            break;
        };
        let follow_body = build_openai_cua_output_body(model, resp_id, call_id, img);
        parsed = post_openai_responses(&client, &api_key, &follow_body).await?;
        insp = inspect_cua_response(&parsed);
        auto_rounds += 1;
    }

    if insp.has_computer_call {
        cua_state.previous_response_id = insp.response_id;
        cua_state.pending_call_id = insp.call_id;
    } else {
        *cua_state = CuaTurnState::default();
    }

    let mut lines = translate_cua_response_to_dsl(&parsed);
    remap_cua_lines_to_desktop(&mut lines, jpeg_bytes, screenshot_hint);
    crate::setup::wipe_secret(&mut api_key);
    Ok(Box::pin(stream::iter(lines.into_iter().map(Ok))))
}

fn parse_screen_size(hint: &str) -> Option<(u32, u32)> {
    let marker = "Screen size:";
    let rest = hint.split(marker).nth(1)?;
    let token = rest.split_whitespace().next()?;
    let (w, h) = token.split_once('x')?;
    let w = w.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
    let h = h.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
    Some((w, h))
}

/// OpenAI computer-use sees the (possibly downscaled) JPEG. Map image-space
/// coordinates back to physical desktop pixels before SaiVa executes them.
pub fn remap_cua_lines_to_desktop(lines: &mut [String], jpeg: Option<&[u8]>, hint: &str) {
    let Some((desktop_w, desktop_h)) = parse_screen_size(hint) else {
        return;
    };
    let Some(jpeg) = jpeg else {
        return;
    };
    let Some((image_w, image_h)) = saiva_core::jpeg_dimensions(jpeg) else {
        return;
    };
    if image_w == 0 || image_h == 0 || (image_w == desktop_w && image_h == desktop_h) {
        return;
    }
    for line in lines.iter_mut() {
        *line = remap_cua_line(line, image_w, image_h, desktop_w, desktop_h);
    }
}

fn remap_cua_line(
    line: &str,
    image_w: u32,
    image_h: u32,
    desktop_w: u32,
    desktop_h: u32,
) -> String {
    let trimmed = line.trim_end_matches('\n');
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.is_empty() {
        return line.to_string();
    }
    let map = |x: &str, y: &str| -> Option<(i32, i32)> {
        let x = x.parse().ok()?;
        let y = y.parse().ok()?;
        Some(saiva_core::map_image_point_to_desktop(
            x, y, image_w, image_h, desktop_w, desktop_h,
        ))
    };
    let rewritten = match parts[0] {
        "click" | "right_click" | "double_click" | "double" | "move" | "hover"
            if parts.len() >= 3 =>
        {
            map(parts[1], parts[2]).map(|(x, y)| {
                let rest = if parts.len() > 3 {
                    format!(" {}", parts[3..].join(" "))
                } else {
                    String::new()
                };
                format!("{} {x} {y}{rest}", parts[0])
            })
        }
        "scroll" if parts.len() >= 5 => map(parts[1], parts[2])
            .map(|(x, y)| format!("scroll {x} {y} {} {}", parts[3], parts[4])),
        "drag" if parts.len() >= 5 => {
            let a = map(parts[1], parts[2]);
            let b = map(parts[3], parts[4]);
            match (a, b) {
                (Some((x1, y1)), Some((x2, y2))) => Some(format!("drag {x1} {y1} {x2} {y2}")),
                _ => None,
            }
        }
        _ => None,
    };
    match rewritten {
        Some(s) if line.ends_with('\n') => format!("{s}\n"),
        Some(s) => s,
        None => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cua_lines_remap_from_scaled_jpeg_space() {
        // Minimal JPEG with SOF0 1920x1080.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        jpeg.extend_from_slice(&1080u16.to_be_bytes());
        jpeg.extend_from_slice(&1920u16.to_be_bytes());
        jpeg.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        let mut lines = vec!["click 960 540\n".into(), "scroll 100 200 0 -3\n".into()];
        remap_cua_lines_to_desktop(&mut lines, Some(&jpeg), "Screen size: 3840x2160 pixels.");
        assert_eq!(lines[0], "click 1920 1080\n");
        assert_eq!(lines[1], "scroll 200 400 0 -3\n");
    }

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
        let content = user_message_content(
            "Select unread.",
            "Screen size: 1920x1080 pixels.",
            Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        );
        let parts = content.as_array().expect("multimodal array");
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("1920x1080"));
        assert_eq!(parts[1]["type"], "image_url");
        assert!(parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,/9j/"));
        assert_eq!(parts[1]["image_url"]["detail"], "high");
    }

    #[test]
    fn vision_detail_defaults_to_high_for_all_requests() {
        assert_eq!(
            vision_detail_for_request("Current user request: Select unread."),
            "high"
        );
        assert_eq!(
            vision_detail_for_request("Current user request: Open Microsoft Edge"),
            "high"
        );
        assert_eq!(vision_detail_for_request("scroll down chat window"), "high");
        assert_eq!(
            vision_detail_for_request(
                "go to calendar and check for the meeting scheduled for me today"
            ),
            "high"
        );
        let content = user_message_content(
            "Current user request: click Unread filter",
            "Screen size: 1920x1080 pixels.",
            Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        );
        assert_eq!(
            content.as_array().unwrap()[1]["image_url"]["detail"],
            "high"
        );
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
    fn planner_prompt_warns_bare_open_uses_os_default_browser() {
        let p = planner_system_prompt();
        assert!(p.contains("OS default browser"));
        assert!(p.contains(r#"open "https://..." in "<browser>""#));
        assert!(p.contains("https://youtube.com"));
        assert!(p.contains("Google Chrome"));
        assert!(p.contains("never bare open"));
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
        assert!(
            p.contains("click the To input, type the recipient email address, then press enter")
        );
        assert!(p.contains("click the Subject input"));
        assert!(p.contains("click the email body area below the subject line"));
        assert!(p.contains("verify against the CURRENT screenshot"));
        assert!(p.contains("NEVER assume earlier commands succeeded from conversation history"));
    }

    #[test]
    fn planner_prompt_treats_foreground_app_as_ground_truth_and_keeps_say_clean() {
        let p = planner_system_prompt();
        assert!(
            p.contains("Treat them as authoritative for which application is currently focused")
        );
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
        let gemini =
            r#"{"error":{"code":400,"message":"API key not valid","status":"INVALID_ARGUMENT"}}"#;
        assert_eq!(extract_error_message(gemini), "API key not valid");
        let rpc = r#"{"message":"Missing or invalid Authorization header."}"#;
        assert_eq!(
            extract_error_message(rpc),
            "Missing or invalid Authorization header."
        );
    }

    #[test]
    fn gemini_chat_body_keeps_data_uri_and_omits_openai_only_fields() {
        assert!(!is_reasoning_model("gemini-3.8-flash"));
        assert!(is_gemini_model("gemini-3.8-flash"));
        assert!(is_gemini_model("models/gemini-3.8-flash"));
        let body = build_openai_chat_body(
            "gemini-3.8-flash",
            "Current user request: click Send",
            "Screen size: 1920x1080 pixels.",
            Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        );
        assert_eq!(body["model"], "gemini-3.8-flash");
        assert_eq!(body["stream"], true);
        assert!(body.get("max_completion_tokens").is_none());
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("max_tokens").is_none());
        let image = &body["messages"][1]["content"][1]["image_url"];
        assert!(image["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
        assert!(image.get("detail").is_none());
    }

    #[test]
    fn sse_parser_accepts_gemini_content_part_arrays_and_empty_trailers() {
        let mut buf = String::new();
        buf.push_str("data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"say \\\"hi\\\"\\n\"}]}}]}\n");
        assert_eq!(drain_complete_sse_lines(&mut buf), "say \"hi\"\n");
        buf.push_str("data: \n\ndata: [DONE]\n");
        assert_eq!(drain_complete_sse_lines(&mut buf), "");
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
        assert_eq!(
            reasoning_effort_from_value(Some("medium")).as_deref(),
            Some("medium")
        );
        assert_eq!(reasoning_effort_from_value(Some("none")), None);
    }

    #[test]
    fn planner_prompt_mentions_som_boxes_click_element_and_ruler() {
        let p = planner_system_prompt();
        assert!(p.contains("click #N"));
        assert!(p.contains("Set-of-Mark visual grounding"));
        assert!(p.contains("200px pixel ruler"));
        assert!(
            p.contains("NEVER click inside the email body area to type a recipient email address")
        );
    }

    #[test]
    fn openai_cua_request_uses_computer_tool_and_original_detail() {
        let body = build_openai_cua_body(
            "gpt-5.4",
            "Current user request: compose email",
            "Screen size: 1920x1080 pixels.",
            Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        );
        assert_eq!(body["model"], "gpt-5.4");
        assert_eq!(body["tools"][0]["type"], "computer");
        assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(body["input"][0]["content"][1]["detail"], "original");
        assert!(body["instructions"]
            .as_str()
            .unwrap()
            .contains("Grok Bot.exe"));
        assert!(is_cua_brain_spec("openai-cua:gpt-5.4"));
        assert!(use_cua_from_value(Some("1")));
        assert!(!use_cua_from_value(Some("0")));
        assert!(!use_cua_from_value(None));
    }

    #[test]
    fn translates_openai_cua_computer_call_actions_to_saiva_dsl() {
        let resp = serde_json::json!({
            "output": [
                {
                    "type": "computer_call",
                    "call_id": "call_1",
                    "actions": [
                        {"type": "click", "x": 959, "y": 307, "button": "left"},
                        {"type": "type", "text": "vani.k@snapwork.com"},
                        {"type": "keypress", "keys": ["Return"]},
                        {"type": "double_click", "x": 400, "y": 200},
                        {"type": "click", "x": 500, "y": 300, "button": "right"},
                        {"type": "scroll", "x": 600, "y": 400, "scroll_x": 0, "scroll_y": 300},
                        {"type": "keypress", "keys": ["CTRL", "A"]},
                        {"type": "drag", "path": [{"x": 10, "y": 20}, {"x": 110, "y": 120}]},
                        {"type": "wait"},
                        {"type": "screenshot"}
                    ]
                }
            ]
        });
        let lines = translate_cua_response_to_dsl(&resp);
        assert_eq!(lines[0], "click 959 307\n");
        assert_eq!(lines[1], "type \"vani.k@snapwork.com\"\n");
        assert_eq!(lines[2], "press enter\n");
        assert_eq!(lines[3], "double_click 400 200\n");
        assert_eq!(lines[4], "right_click 500 300\n");
        assert_eq!(lines[5], "scroll 600 400 0 -3\n");
        assert_eq!(lines[6], "press ctrl+a\n");
        assert_eq!(lines[7], "drag 10 20 110 120\n");
        assert_eq!(lines[8], "wait 500\n");
        assert_eq!(lines[9], "wait 150\n");
        assert!(!lines.iter().any(|l| l.starts_with("done ")));

        // Every generated line must parse cleanly through saiva-protocol!
        for line in &lines {
            let parsed = saiva_protocol::parse_line(line);
            assert!(
                matches!(parsed, saiva_protocol::ParseOutcome::Command(_)),
                "CUA line failed to parse: {line} -> {parsed:?}"
            );
        }

        // Message-only response emits say + done
        let done_resp = serde_json::json!({
            "output": [
                {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "Sent the email to Vani."}]
                }
            ]
        });
        let done_lines = translate_cua_response_to_dsl(&done_resp);
        assert_eq!(done_lines[0], "say \"Sent the email to Vani.\"\n");
        assert!(done_lines[1].starts_with("done "));
    }

    #[test]
    fn inspects_screenshot_only_computer_call_and_builds_computer_call_output() {
        let shot_resp = serde_json::json!({
            "id": "resp_turn1",
            "output": [
                {
                    "type": "computer_call",
                    "call_id": "call_shot_1",
                    "actions": [{"type": "screenshot"}]
                }
            ]
        });
        let insp = inspect_cua_response(&shot_resp);
        assert_eq!(insp.response_id.as_deref(), Some("resp_turn1"));
        assert_eq!(insp.call_id.as_deref(), Some("call_shot_1"));
        assert!(insp.has_computer_call);
        assert!(insp.is_screenshot_only);

        let out_body = build_openai_cua_output_body(
            "gpt-5.4",
            "resp_turn1",
            "call_shot_1",
            &[0xFF, 0xD8, 0xFF, 0xD9],
        );
        assert_eq!(out_body["model"], "gpt-5.4");
        assert_eq!(out_body["previous_response_id"], "resp_turn1");
        assert_eq!(out_body["input"][0]["type"], "computer_call_output");
        assert_eq!(out_body["input"][0]["call_id"], "call_shot_1");
        assert_eq!(
            out_body["input"][0]["output"]["type"],
            "computer_screenshot"
        );
        assert_eq!(out_body["input"][0]["output"]["detail"], "original");

        let action_resp = serde_json::json!({
            "id": "resp_turn2",
            "output": [
                {
                    "type": "computer_call",
                    "call_id": "call_act_2",
                    "actions": [
                        {"type": "keypress", "keys": ["WIN"]},
                        {"type": "type", "text": "Microsoft Edge"},
                        {"type": "keypress", "keys": ["ENTER"]}
                    ]
                }
            ]
        });
        let insp2 = inspect_cua_response(&action_resp);
        assert!(insp2.has_computer_call);
        assert!(!insp2.is_screenshot_only);
        let dsl = translate_cua_response_to_dsl(&action_resp);
        assert_eq!(
            dsl,
            vec!["press win\n", "type \"Microsoft Edge\"\n", "press enter\n"]
        );
    }

    #[test]
    fn cua_step_note_carries_preflight_and_readback_problems() {
        let prompt = "Actions already taken:\nStep 1 executed: click 1 2\nStep 1 failed: press enter -> preflight_failed: focus_changed; re-observe before acting\nStep 2 executed: type \"hi\" [readback: MISMATCH, field does not show the typed text]";
        let note = compact_cua_step_note(prompt, "").expect("note");
        assert!(
            note.contains("preflight_failed") && note.contains("readback: MISMATCH"),
            "{note}"
        );
        assert!(!note.contains("click 1 2"), "{note}");
    }

    #[test]
    fn cua_output_body_with_note_attaches_ground_truth_state() {
        let note = compact_cua_step_note(
            "Foreground app (OS-reported ground truth): active_app=\"chrome.exe\"; window_title=\"YouTube\".\nWarning: click at (100,200) did not change the screen",
            "Screen size: 1920x1080\nVisible windows (front-to-back, physical pixels):\nchrome.exe \"YouTube\" @ (0,0)-(1920,1032)\n#1 Search (Edit) @ (800,140)",
        )
        .expect("step note present");
        assert!(note.contains("chrome.exe"));
        assert!(note.contains("Warning:"));
        assert!(note.contains("Visible windows"));
        let body = build_openai_cua_output_body_with_note(
            "gpt-5.4",
            "resp_1",
            "call_1",
            b"fake-jpg",
            Some(&note),
        );
        assert_eq!(body["input"].as_array().unwrap().len(), 2);
        assert_eq!(body["input"][0]["type"], "computer_call_output");
        assert_eq!(body["input"][1]["role"], "user");
        assert!(body["input"][1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Visible windows"));
        let instr = cua_system_instructions();
        assert!(instr.contains("Telugu"));
        assert!(instr.contains("Anti-gibberish"));
        assert!(instr.contains("Click-then-type completion rule"));
        assert!(instr.contains("phonetically misheard"));
    }
}
