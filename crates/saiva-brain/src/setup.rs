//! LLM provider setup: presets, secret-safe config writes, credential lookup,
//! first-run detection, and a lightweight connection test.
//!
//! API keys never belong in `config.toml`. Non-secret metadata is written
//! atomically; secrets go to the OS credential store (Windows Credential
//! Manager on Windows).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, ProviderConfig};
use crate::error::BrainError;
use crate::http::{planner_client, send_with_retry, CONNECT_TIMEOUT};
use crate::roles::RoleBinding;

/// Credential Manager / store prefix. Full names look like `saiva/openai`.
pub const CREDENTIAL_PREFIX: &str = "saiva";

static LLM_SETUP_SAVED: AtomicBool = AtomicBool::new(false);

/// Built-in LLM providers the setup UI and runtime understand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub default_model: &'static str,
    pub default_base_url: &'static str,
    pub key_env: &'static str,
    pub requires_key: bool,
    pub allows_custom_base_url: bool,
}

pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "openai",
        label: "OpenAI",
        default_model: "gpt-6-luna",
        default_base_url: "https://api.openai.com/v1",
        key_env: "OPENAI_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
    ProviderPreset {
        id: "openrouter",
        label: "OpenRouter",
        default_model: "openai/gpt-6-luna",
        default_base_url: "https://openrouter.ai/api/v1",
        key_env: "OPENROUTER_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
    ProviderPreset {
        id: "groq",
        label: "Groq",
        default_model: "openai/gpt-oss-120b",
        default_base_url: "https://api.groq.com/openai/v1",
        key_env: "GROQ_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
    ProviderPreset {
        id: "deepseek",
        label: "DeepSeek",
        default_model: "deepseek-flash",
        default_base_url: "https://api.deepseek.com",
        key_env: "DEEPSEEK_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
    ProviderPreset {
        id: "gemini",
        label: "Google Gemini",
        // gemini-2.5-flash was deprecated on 2026-12-01; 3.8 Flash is the
        // current GA vision-capable Flash model on the Gemini API.
        default_model: "gemini-3.8-flash",
        default_base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        key_env: "GEMINI_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
    ProviderPreset {
        id: "custom",
        label: "Custom OpenAI-compatible",
        default_model: "gpt-6-luna",
        default_base_url: "",
        key_env: "CUSTOM_API_KEY",
        requires_key: true,
        allows_custom_base_url: true,
    },
];

pub fn preset_by_id(id: &str) -> Option<&'static ProviderPreset> {
    let id = id.trim().to_ascii_lowercase();
    PROVIDER_PRESETS.iter().find(|p| p.id == id)
}

pub fn default_key_env(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openrouter" => "OPENROUTER_API_KEY",
        "groq" => "GROQ_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "gemini" => "GEMINI_API_KEY",
        "ollama" => "",
        "custom" => "CUSTOM_API_KEY",
        _ => "OPENAI_API_KEY",
    }
}

pub fn default_base_url(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openrouter" => "https://openrouter.ai/api/v1",
        "groq" => "https://api.groq.com/openai/v1",
        "deepseek" => "https://api.deepseek.com",
        "gemini" => "https://generativelanguage.googleapis.com/v1beta/openai",
        "ollama" => "http://127.0.0.1:11434/v1",
        "custom" => "",
        _ => "https://api.openai.com/v1",
    }
}

pub fn credential_name_for(provider: &str) -> String {
    format!(
        "{CREDENTIAL_PREFIX}/{}",
        provider.trim().to_ascii_lowercase()
    )
}

pub fn provider_requires_key(provider: &str) -> bool {
    !matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "fake" | "local" | "ollama"
    )
}

/// Overwrite a secret buffer in place, then clear it.
pub fn wipe_secret(value: &mut String) {
    // SAFETY: we only write zeros over the existing UTF-8 bytes, then clear.
    unsafe {
        value.as_bytes_mut().fill(0);
    }
    value.clear();
}

/// Read a generic credential from the OS store. Linux and other non-Windows
/// targets have no Credential Manager, so this returns `None`.
pub fn read_os_credential(name: &str) -> Option<String> {
    #[cfg(windows)]
    {
        windows_cred_read(name)
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

pub fn write_os_credential(name: &str, secret: &str) -> Result<(), BrainError> {
    #[cfg(windows)]
    {
        windows_cred_write(name, secret)
    }
    #[cfg(not(windows))]
    {
        let _ = (name, secret);
        Err(BrainError::Config(
            "saving API keys requires Windows Credential Manager".into(),
        ))
    }
}

pub fn delete_os_credential(name: &str) -> Result<(), BrainError> {
    #[cfg(windows)]
    {
        windows_cred_delete(name);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Ok(())
    }
}

#[cfg(windows)]
fn windows_cred_read(name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    unsafe {
        let target: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        if CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred).is_err() {
            return None;
        }
        let c = &*cred;
        let slice = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let secret = String::from_utf8_lossy(slice).into_owned();
        CredFree(cred.cast());
        if secret.trim().is_empty() {
            None
        } else {
            Some(secret)
        }
    }
}

#[cfg(windows)]
fn windows_cred_write(name: &str, secret: &str) -> Result<(), BrainError> {
    use windows::core::PWSTR;
    use windows::Win32::Security::Credentials::{
        CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    unsafe {
        let mut target: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut blob = secret.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        let result = CredWriteW(&cred, 0).map_err(|e| BrainError::Config(e.to_string()));
        blob.fill(0);
        result
    }
}

#[cfg(windows)]
fn windows_cred_delete(name: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    unsafe {
        let target: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None);
    }
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Resolve the API key for a provider.
///
/// Precedence:
/// 1. `key_env` from config, or the provider's default env var
/// 2. `credential_name` from config, or `saiva/<provider>`
/// 3. OS credential store / injected lookup
pub fn resolve_api_key_with<E, C>(
    provider: &str,
    cfg: Option<&ProviderConfig>,
    env_lookup: E,
    cred_lookup: C,
) -> Option<String>
where
    E: Fn(&str) -> Option<String>,
    C: Fn(&str) -> Option<String>,
{
    let key_env = cfg
        .and_then(|c| c.key_env.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_key_env(provider));
    if !key_env.is_empty() {
        if let Some(val) = env_lookup(key_env)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            return Some(val);
        }
    }
    let cred_name = cfg
        .and_then(|c| c.credential_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| credential_name_for(provider));
    cred_lookup(&cred_name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn resolve_runtime_api_key(provider: &str, app: &AppConfig) -> Option<String> {
    let cfg = app.providers.get(provider);
    resolve_api_key_with(provider, cfg, nonempty_env, read_os_credential)
}

pub fn resolve_base_url(provider: &str, app: &AppConfig) -> String {
    if let Some(url) = app
        .providers
        .get(provider)
        .and_then(|c| c.base_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return url.trim_end_matches('/').to_string();
    }
    default_base_url(provider).trim_end_matches('/').to_string()
}

pub fn chat_completions_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

pub fn models_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/models") {
        base.to_string()
    } else {
        format!("{base}/models")
    }
}

/// Disk config without applying process environment overrides.
pub fn load_disk_config() -> AppConfig {
    let path = AppConfig::default_config_path();
    if path.exists() {
        AppConfig::load(&path).unwrap_or_default()
    } else {
        AppConfig::default()
    }
}

pub fn config_file_exists() -> bool {
    AppConfig::default_config_path().exists()
}

/// Inputs for first-run / startup prompting. All fields are explicit so tests
/// do not depend on the live environment.
#[derive(Debug, Clone)]
pub struct SetupPromptContext {
    pub interactive_startup: bool,
    pub automated: bool,
    pub config_file_exists: bool,
    pub disk_brain: String,
    pub env_brain_override: Option<String>,
    pub has_any_provider_env_key: bool,
    pub has_saved_credential: bool,
}

pub fn env_flag_set(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub fn is_automated_session() -> bool {
    env_flag_set("CI")
        || env_flag_set("SAIVA_NO_SETUP")
        || std::env::var("SAIVA_STT").ok().as_deref() == Some("fixture")
}

/// True when a setup dialog can be shown without hanging a headless session.
pub fn interactive_desktop_from(session_name: Option<&str>, automated: bool) -> bool {
    if automated {
        return false;
    }
    !session_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("services")
                || name.eq_ignore_ascii_case("service")
                || name.eq_ignore_ascii_case("0")
        })
}

pub fn interactive_desktop_available() -> bool {
    interactive_desktop_from(
        std::env::var("SESSIONNAME").ok().as_deref(),
        is_automated_session(),
    )
}

pub const PROVIDER_ENV_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "GROQ_API_KEY",
    "DEEPSEEK_API_KEY",
    "GEMINI_API_KEY",
    "CUSTOM_API_KEY",
];

pub fn any_provider_env_key_present() -> bool {
    PROVIDER_ENV_KEYS
        .iter()
        .any(|name| nonempty_env(name).is_some())
}

pub fn any_saved_provider_credential() -> bool {
    PROVIDER_PRESETS
        .iter()
        .any(|p| read_os_credential(&credential_name_for(p.id)).is_some())
}

pub fn live_setup_prompt_context(interactive_startup: bool) -> SetupPromptContext {
    let disk = load_disk_config();
    SetupPromptContext {
        interactive_startup,
        automated: is_automated_session(),
        config_file_exists: config_file_exists(),
        disk_brain: disk.routing.brain,
        env_brain_override: std::env::var("SAIVA_BRAIN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        has_any_provider_env_key: any_provider_env_key_present(),
        has_saved_credential: any_saved_provider_credential(),
    }
}

/// True when daemon startup should open the LLM setup dialog.
pub fn should_prompt_llm_setup(ctx: &SetupPromptContext) -> bool {
    if !ctx.interactive_startup || ctx.automated {
        return false;
    }
    if ctx
        .env_brain_override
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("fake:demo"))
    {
        return false;
    }
    if ctx.has_any_provider_env_key || ctx.has_saved_credential {
        return false;
    }
    let brain = ctx.disk_brain.trim();
    let provider = RoleBinding::new(brain).provider().to_ascii_lowercase();
    if provider == "fake" {
        // Default / missing config uses fake:demo. An explicit on-disk fake:demo
        // means the user chose local demo mode.
        return !ctx.config_file_exists;
    }
    if !provider_requires_key(&provider) {
        return false;
    }
    true
}

/// After env overrides, decide whether the selected cloud brain still lacks a key.
pub fn brain_missing_usable_key(app: &AppConfig) -> bool {
    let binding = app.binding(crate::roles::Role::Brain);
    let provider = binding.provider();
    if !provider_requires_key(provider) {
        return false;
    }
    resolve_runtime_api_key(provider, app).is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySaveAction {
    Keep,
    Replace,
    Clear,
}

#[derive(Debug, Clone)]
pub struct LlmSetupDraft {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub key_action: KeySaveAction,
    #[allow(dead_code)]
    pub custom_instructions: String,
}

impl LlmSetupDraft {
    pub fn validate(&self) -> Result<(), String> {
        let provider = self.provider.trim().to_ascii_lowercase();
        if preset_by_id(&provider).is_none() && provider != "ollama" {
            return Err(format!("unsupported provider `{provider}`"));
        }
        if self.model.trim().is_empty() {
            return Err("model name is required".into());
        }
        if provider == "custom" && self.base_url.trim().is_empty() {
            return Err("custom providers need a base URL".into());
        }
        if self.key_action == KeySaveAction::Replace && self.api_key.trim().is_empty() {
            return Err("enter an API key or keep the saved key".into());
        }
        Ok(())
    }
}

/// Current dialog defaults loaded from disk + credential store. Never includes
/// the secret itself; `has_saved_key` only reports presence.
#[derive(Debug, Clone)]
pub struct LlmSetupState {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub has_saved_key: bool,
    pub has_env_key: bool,
}

pub fn load_setup_state() -> LlmSetupState {
    let cfg = load_disk_config();
    let binding = cfg.binding(crate::roles::Role::Brain);
    let mut provider = binding.provider().to_ascii_lowercase();
    if preset_by_id(&provider).is_none() {
        provider = "openai".into();
    }
    let preset = preset_by_id(&provider)
        .copied()
        .unwrap_or(PROVIDER_PRESETS[0]);
    let model = if binding.model().is_empty() || binding.provider() == "fake" {
        preset.default_model.to_string()
    } else {
        binding.model().to_string()
    };
    let base_url = cfg
        .providers
        .get(&provider)
        .and_then(|c| c.base_url.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| preset.default_base_url.to_string());
    let cred_name = cfg
        .providers
        .get(&provider)
        .and_then(|c| c.credential_name.clone())
        .unwrap_or_else(|| credential_name_for(&provider));
    LlmSetupState {
        provider,
        model,
        base_url,
        has_saved_key: read_os_credential(&cred_name).is_some(),
        has_env_key: nonempty_env(preset.key_env).is_some(),
    }
}

fn serialize_config(cfg: &AppConfig) -> Result<String, BrainError> {
    let text = toml::to_string_pretty(cfg).map_err(|e| BrainError::Config(e.to_string()))?;
    if crate::config::contains_plaintext_api_key(&text) {
        return Err(BrainError::Config(
            "plaintext secrets are not allowed in config".into(),
        ));
    }
    Ok(text)
}

pub fn write_config_atomic(path: &Path, cfg: &AppConfig) -> Result<(), BrainError> {
    let text = serialize_config(cfg)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| BrainError::Io(e.to_string()))?;
        }
    }
    let tmp = tmp_path(path);
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| BrainError::Io(e.to_string()))?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).map_err(|e| BrainError::Io(e.to_string()))
        }
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

/// Merge LLM provider metadata into the on-disk config, preserving voice,
/// routing.speech, memlayer, and unrelated providers.
pub fn apply_llm_setup_to_config(cfg: &mut AppConfig, draft: &LlmSetupDraft) -> Result<(), String> {
    draft.validate()?;
    let provider = draft.provider.trim().to_ascii_lowercase();
    let preset = preset_by_id(&provider);
    let model = draft.model.trim();
    cfg.routing.brain = format!("{provider}:{model}");
    let default_url = preset.map(|p| p.default_base_url).unwrap_or("");
    let base = draft.base_url.trim().trim_end_matches('/');
    let base_url = if base.is_empty() || base == default_url {
        if provider == "custom" {
            Some(base.to_string())
        } else {
            None
        }
    } else {
        Some(base.to_string())
    };
    let key_env = preset
        .map(|p| p.key_env.to_string())
        .filter(|s| !s.is_empty());
    cfg.providers.insert(
        provider.clone(),
        ProviderConfig {
            kind: "openai-compat".into(),
            base_url,
            key_env,
            credential_name: Some(credential_name_for(&provider)),
        },
    );
    cfg.custom_instructions = saiva_core::sanitize_custom_instructions(&draft.custom_instructions);
    Ok(())
}

pub fn save_llm_setup(draft: &LlmSetupDraft) -> Result<(), BrainError> {
    save_llm_setup_to(draft, &AppConfig::default_config_path())
}

pub fn save_llm_setup_to(draft: &LlmSetupDraft, path: &Path) -> Result<(), BrainError> {
    let mut cfg = if path.exists() {
        AppConfig::load(path)?
    } else {
        AppConfig::default()
    };
    apply_llm_setup_to_config(&mut cfg, draft).map_err(BrainError::Config)?;
    let provider = draft.provider.trim().to_ascii_lowercase();
    let cred_name = credential_name_for(&provider);
    match draft.key_action {
        KeySaveAction::Keep => {}
        KeySaveAction::Replace => {
            write_os_credential(&cred_name, draft.api_key.trim())?;
        }
        KeySaveAction::Clear => {
            delete_os_credential(&cred_name)?;
        }
    }
    write_config_atomic(path, &cfg)?;
    LLM_SETUP_SAVED.store(true, Ordering::SeqCst);
    Ok(())
}

pub fn mark_llm_setup_saved() {
    LLM_SETUP_SAVED.store(true, Ordering::SeqCst);
}

pub fn take_llm_setup_saved() -> bool {
    LLM_SETUP_SAVED.swap(false, Ordering::SeqCst)
}

#[derive(Debug, Clone)]
pub struct ConnectionTestRequest {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
}

/// Blocking wrapper used by the Win32 dialog worker thread.
pub fn test_provider_connection_blocking(req: &ConnectionTestRequest) -> Result<String, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("could not start HTTP runtime: {e}"))?;
    rt.block_on(test_provider_connection(req))
}

/// GET `{base}/models` with the same connect timeout as planner traffic.
/// Error strings never include the API key.
pub async fn test_provider_connection(req: &ConnectionTestRequest) -> Result<String, String> {
    let provider = req.provider.trim().to_ascii_lowercase();
    let base = if req.base_url.trim().is_empty() {
        default_base_url(&provider).to_string()
    } else {
        req.base_url.trim().trim_end_matches('/').to_string()
    };
    if base.is_empty() {
        return Err("base URL is required".into());
    }
    if provider_requires_key(&provider) && req.api_key.trim().is_empty() {
        return Err("API key is missing".into());
    }
    let client = planner_client().map_err(|e| e.to_string())?;
    let url = models_url(&base);
    let key = req.api_key.trim().to_string();
    let resp = send_with_retry(|| {
        let mut builder = client.get(&url).timeout(CONNECT_TIMEOUT.saturating_mul(3));
        if !key.is_empty() {
            builder = builder.bearer_auth(&key);
        }
        builder
    })
    .await
    .map_err(|e| sanitize_http_error(&e.to_string(), &key))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(format!(
            "Connection succeeded ({provider}, HTTP {})",
            status.as_u16()
        ));
    }
    let body = resp.text().await.unwrap_or_default();
    let detail = sanitize_http_error(&extract_error_message(&body), &key);
    Err(format!(
        "Connection failed ({provider}, HTTP {}): {detail}",
        status.as_u16()
    ))
}

fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = v["error"]["message"].as_str() {
            return msg.to_string();
        }
        // Gemini OpenAI-compat errors sometimes use google.rpc.Status
        // (`message` / `error.status`) instead of OpenAI's nested object.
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

fn sanitize_http_error(message: &str, key: &str) -> String {
    let mut out = message.to_string();
    if !key.is_empty() {
        out = out.replace(key, "[redacted]");
    }
    saiva_core::scrub_secrets(&out)
}

/// Resolve the key the dialog should test: typed value, else saved credential,
/// else the provider env var.
pub fn key_for_connection_test(provider: &str, typed: &str) -> String {
    if !typed.trim().is_empty() {
        return typed.trim().to_string();
    }
    let cfg = load_disk_config();
    resolve_runtime_api_key(provider, &cfg).unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSaveReport {
    pub provider: String,
    pub brain: String,
    pub credential_name: String,
    pub config_path: String,
}

pub fn setup_save_report(draft: &LlmSetupDraft) -> SetupSaveReport {
    let provider = draft.provider.trim().to_ascii_lowercase();
    SetupSaveReport {
        provider: provider.clone(),
        brain: format!("{provider}:{}", draft.model.trim()),
        credential_name: credential_name_for(&provider),
        config_path: AppConfig::default_config_path().display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn cred_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn presets_cover_supported_cloud_providers_and_custom() {
        let ids: Vec<_> = PROVIDER_PRESETS.iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            vec![
                "openai",
                "openrouter",
                "groq",
                "deepseek",
                "gemini",
                "custom"
            ]
        );
        assert_eq!(preset_by_id("openai").unwrap().default_model, "gpt-6-luna");
        assert_eq!(
            preset_by_id("openrouter").unwrap().default_model,
            "openai/gpt-6-luna"
        );
        assert_eq!(
            preset_by_id("groq").unwrap().default_model,
            "openai/gpt-oss-120b"
        );
        assert_eq!(
            preset_by_id("deepseek").unwrap().default_model,
            "deepseek-flash"
        );
        assert_eq!(preset_by_id("custom").unwrap().key_env, "CUSTOM_API_KEY");
        let gemini = preset_by_id("gemini").unwrap();
        assert_eq!(gemini.label, "Google Gemini");
        assert_eq!(gemini.default_model, "gemini-3.8-flash");
        assert_eq!(
            gemini.default_base_url,
            "https://generativelanguage.googleapis.com/v1beta/openai"
        );
        assert_eq!(gemini.key_env, "GEMINI_API_KEY");
        assert_eq!(credential_name_for("gemini"), "saiva/gemini");
        assert_eq!(default_key_env("gemini"), "GEMINI_API_KEY");
        assert!(PROVIDER_ENV_KEYS.contains(&"GEMINI_API_KEY"));
        assert_eq!(
            preset_by_id("OpenRouter").unwrap().default_base_url,
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(preset_by_id("groq").unwrap().key_env, "GROQ_API_KEY");
        assert_eq!(credential_name_for("DeepSeek"), "saiva/deepseek");
        assert!(preset_by_id("custom").unwrap().default_base_url.is_empty());
    }

    #[test]
    fn draft_validation_requires_model_and_custom_base_url() {
        let mut draft = LlmSetupDraft {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            key_action: KeySaveAction::Keep,
            custom_instructions: String::new(),
        };
        assert!(draft.validate().is_ok());
        draft.model.clear();
        assert!(draft.validate().is_err());
        draft.model = "local-model".into();
        draft.provider = "custom".into();
        draft.base_url.clear();
        assert!(draft.validate().unwrap_err().contains("base URL"));
        draft.base_url = "http://127.0.0.1:8080/v1".into();
        draft.key_action = KeySaveAction::Replace;
        assert!(draft.validate().is_err());
        draft.api_key = "sk-test".into();
        assert!(draft.validate().is_ok());
    }

    #[test]
    fn env_key_wins_over_saved_credential() {
        let cfg = ProviderConfig {
            kind: "openai-compat".into(),
            base_url: None,
            key_env: Some("OPENAI_API_KEY".into()),
            credential_name: Some("saiva/openai".into()),
        };
        let key = resolve_api_key_with(
            "openai",
            Some(&cfg),
            env_map(&[("OPENAI_API_KEY", "env-secret")]),
            cred_map(&[("saiva/openai", "stored-secret")]),
        );
        assert_eq!(key.as_deref(), Some("env-secret"));
    }

    #[test]
    fn credential_store_used_when_env_missing() {
        let key = resolve_api_key_with(
            "groq",
            None,
            env_map(&[]),
            cred_map(&[("saiva/groq", "gsk-stored")]),
        );
        assert_eq!(key.as_deref(), Some("gsk-stored"));
    }

    #[test]
    fn gemini_env_key_wins_over_saved_credential() {
        let key = resolve_api_key_with(
            "gemini",
            None,
            env_map(&[("GEMINI_API_KEY", "gem-env")]),
            cred_map(&[("saiva/gemini", "gem-stored")]),
        );
        assert_eq!(key.as_deref(), Some("gem-env"));
    }

    #[test]
    fn gemini_credential_used_when_env_missing() {
        let key = resolve_api_key_with(
            "gemini",
            None,
            env_map(&[]),
            cred_map(&[("saiva/gemini", "gem-stored")]),
        );
        assert_eq!(key.as_deref(), Some("gem-stored"));
    }

    #[test]
    fn gemini_openai_compat_urls_append_chat_and_models() {
        let base = default_base_url("gemini");
        assert_eq!(
            chat_completions_url(base),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
        assert_eq!(
            models_url(base),
            "https://generativelanguage.googleapis.com/v1beta/openai/models"
        );
        assert_eq!(
            chat_completions_url("https://generativelanguage.googleapis.com/v1beta/openai/"),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
    }

    #[test]
    fn default_openai_env_still_resolves_without_provider_table() {
        let key = resolve_api_key_with(
            "openai",
            None,
            env_map(&[("OPENAI_API_KEY", "sk-live")]),
            cred_map(&[]),
        );
        assert_eq!(key.as_deref(), Some("sk-live"));
    }

    #[test]
    fn first_run_prompts_only_for_interactive_unconfigured_startup() {
        let base = SetupPromptContext {
            interactive_startup: true,
            automated: false,
            config_file_exists: false,
            disk_brain: "fake:demo".into(),
            env_brain_override: None,
            has_any_provider_env_key: false,
            has_saved_credential: false,
        };
        assert!(should_prompt_llm_setup(&base));

        let mut ctx = base.clone();
        ctx.interactive_startup = false;
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.automated = true;
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.has_any_provider_env_key = true;
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.has_saved_credential = true;
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.config_file_exists = true;
        ctx.disk_brain = "fake:demo".into();
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.env_brain_override = Some("fake:demo".into());
        assert!(!should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.config_file_exists = true;
        ctx.disk_brain = "openai:gpt-4o-mini".into();
        assert!(should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.config_file_exists = true;
        ctx.disk_brain = "gemini:gemini-3.8-flash".into();
        assert!(should_prompt_llm_setup(&ctx));

        let mut ctx = base.clone();
        ctx.has_any_provider_env_key = true;
        ctx.disk_brain = "gemini:gemini-3.8-flash".into();
        assert!(!should_prompt_llm_setup(&ctx));
    }

    #[test]
    fn custom_provider_never_inherits_openai_api_key() {
        let key = resolve_api_key_with(
            "custom",
            None,
            env_map(&[("OPENAI_API_KEY", "sk-openai-must-not-leak")]),
            cred_map(&[]),
        );
        assert!(key.is_none());
        let key = resolve_api_key_with(
            "custom",
            None,
            env_map(&[
                ("OPENAI_API_KEY", "sk-openai-must-not-leak"),
                ("CUSTOM_API_KEY", "custom-secret"),
            ]),
            cred_map(&[]),
        );
        assert_eq!(key.as_deref(), Some("custom-secret"));
        assert_eq!(default_key_env("custom"), "CUSTOM_API_KEY");
    }

    #[test]
    fn setup_dialog_skips_headless_and_automated_sessions() {
        assert!(!interactive_desktop_from(Some("Console"), true));
        assert!(!interactive_desktop_from(Some("Services"), false));
        assert!(interactive_desktop_from(Some("Console"), false));
        let mut ctx = SetupPromptContext {
            interactive_startup: false,
            automated: false,
            config_file_exists: false,
            disk_brain: "fake:demo".into(),
            env_brain_override: None,
            has_any_provider_env_key: false,
            has_saved_credential: false,
        };
        assert!(!should_prompt_llm_setup(&ctx));
        ctx.interactive_startup = true;
        ctx.automated = true;
        assert!(!should_prompt_llm_setup(&ctx));
    }

    #[test]
    fn save_preserves_voice_speech_and_memlayer_and_rejects_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"
version = 1

[providers.openai]
kind = "openai-compat"
key_env = "OPENAI_API_KEY"

[routing]
speech = "parakeet:v3"
brain = "fake:demo"
decide = "local:heuristic"
motor = "local:direct"
verify = "local:os"

[voice]
local_only = true
wake_word = false
stt = "parakeet:v3"
tts = "local:sapi"
stt_language = "te"
stt_prompt = "Contacts: Vani"

[memlayer]
url = "http://127.0.0.1:8000"
tenant_id = "custom-tenant"
application_id = "custom-app"
actor_id = "saikiran"
"#;
        std::fs::write(&path, original).unwrap();
        let draft = LlmSetupDraft {
            provider: "groq".into(),
            model: "openai/gpt-oss-120b".into(),
            base_url: "https://api.groq.com/openai/v1".into(),
            api_key: String::new(),
            key_action: KeySaveAction::Keep,
            custom_instructions: String::new(),
        };
        // Keep does not touch the credential store, so this works on Linux.
        let mut cfg = AppConfig::load(&path).unwrap();
        apply_llm_setup_to_config(&mut cfg, &draft).unwrap();
        write_config_atomic(&path, &cfg).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.to_ascii_lowercase().contains("api_key ="));
        assert!(!saved.contains("sk-"));
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.routing.brain, "groq:openai/gpt-oss-120b");
        assert_eq!(loaded.routing.speech, "parakeet:v3");
        assert_eq!(loaded.voice.stt, "parakeet:v3");
        assert_eq!(loaded.voice.stt_language.as_deref(), Some("te"));
        assert_eq!(loaded.voice.stt_prompt.as_deref(), Some("Contacts: Vani"));
        assert_eq!(
            loaded.memlayer.url.as_deref(),
            Some("http://127.0.0.1:8000")
        );
        assert_eq!(loaded.memlayer.tenant_id, "custom-tenant");
        assert_eq!(
            loaded.providers["groq"].credential_name.as_deref(),
            Some("saiva/groq")
        );
        assert_eq!(
            loaded.providers["groq"].key_env.as_deref(),
            Some("GROQ_API_KEY")
        );
        assert!(loaded.providers.contains_key("openai"));

        let poisoned = saved.replace(
            "brain = \"groq:openai/gpt-oss-120b\"",
            "brain = \"groq:openai/gpt-oss-120b\"\napi_key = \"sk-secret\"",
        );
        assert!(AppConfig::parse(&poisoned).is_err());
    }

    #[test]
    fn wipe_secret_clears_buffer() {
        let mut secret = String::from("sk-live-not-logged");
        wipe_secret(&mut secret);
        assert!(secret.is_empty());
    }

    async fn serve_once(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        format!("http://{addr}/v1")
    }

    #[tokio::test]
    async fn connection_test_reports_success_and_hides_key_on_failure() {
        let ok_base = serve_once(200, "{\"data\":[]}").await;
        let ok = test_provider_connection(&ConnectionTestRequest {
            provider: "custom".into(),
            model: "demo".into(),
            base_url: ok_base,
            api_key: "sk-secret-must-not-leak".into(),
        })
        .await
        .unwrap();
        assert!(ok.contains("succeeded"));
        assert!(!ok.contains("sk-secret-must-not-leak"));

        let fail_base = serve_once(
            401,
            "{\"error\":{\"message\":\"Incorrect API key provided: sk-secret-must-not-leak\"}}",
        )
        .await;
        let err = test_provider_connection(&ConnectionTestRequest {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            base_url: fail_base,
            api_key: "sk-secret-must-not-leak".into(),
        })
        .await
        .unwrap_err();
        assert!(err.contains("failed"));
        assert!(!err.contains("sk-secret-must-not-leak"), "{err}");
    }

    #[tokio::test]
    async fn connection_test_requires_key_for_cloud_providers() {
        let err = test_provider_connection(&ConnectionTestRequest {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
        })
        .await
        .unwrap_err();
        assert!(err.contains("missing"));
    }

    #[test]
    fn reload_flag_is_consumed_once() {
        let _ = take_llm_setup_saved();
        mark_llm_setup_saved();
        assert!(take_llm_setup_saved());
        assert!(!take_llm_setup_saved());
    }
}
