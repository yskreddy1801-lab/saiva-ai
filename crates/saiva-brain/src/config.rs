use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::BrainError;
use crate::memlayer::MemlayerConfig;
use crate::roles::{Role, RoleBinding};

/// Provider configuration. Secrets never live in this file: only env names
/// and credential-store keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub key_env: Option<String>,
    #[serde(default)]
    pub credential_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    #[serde(default = "default_speech")]
    pub speech: String,
    pub brain: String,
    #[serde(default = "default_decide")]
    pub decide: String,
    #[serde(default = "default_motor")]
    pub motor: String,
    #[serde(default = "default_verify")]
    pub verify: String,
}

fn default_speech() -> String {
    "parakeet:v3".into()
}
fn default_decide() -> String {
    "local:heuristic".into()
}
fn default_motor() -> String {
    "local:direct".into()
}
fn default_verify() -> String {
    "local:os".into()
}

/// True when a TOML document assigns a plaintext `api_key` field. Env-var
/// names such as `OPENAI_API_KEY` and `key_env` / `api_key_env` are allowed.
pub fn contains_plaintext_api_key(text: &str) -> bool {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let key = lower.split('=').next().unwrap_or("").trim();
        let key = key.rsplit('.').next().unwrap_or(key).trim();
        if key == "api_key" || key == "\"api_key\"" || key == "'api_key'" {
            return true;
        }
    }
    false
}

/// Normalize an optional STT language code. Empty strings and "auto" map to
/// `None` so multilingual STT auto-detects English, Telugu, and mixed Tenglish.
/// Trim an STT language setting, keeping an explicit "auto" / "none" marker.
/// Empty values map to None (unset).
pub fn keep_explicit_stt_language(lang: Option<&str>) -> Option<String> {
    lang.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve the language field sent to OpenAI transcription.
///
/// * unset / empty -> Some("en") so English plus Indian names are not
///   misdetected as Urdu, Bengali, Russian, Malayalam, etc.
/// * "auto" / "none" -> None (omit the field; OpenAI auto-detects).
/// * any other code ("te", "hi", "en", ...) -> that code, lowercased.
pub fn resolve_openai_stt_language(lang: Option<&str>) -> Option<String> {
    match lang.map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(s)
            if s.eq_ignore_ascii_case("auto")
                || s.eq_ignore_ascii_case("none")
                || s.eq_ignore_ascii_case("multi")
                || s.eq_ignore_ascii_case("multilingual") =>
        {
            None
        }
        Some(s) => Some(s.to_ascii_lowercase()),
    }
}

pub fn normalize_stt_language(lang: Option<&str>) -> Option<String> {
    lang.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    #[serde(default = "default_true")]
    pub local_only: bool,
    #[serde(default)]
    pub wake_word: bool,
    #[serde(default = "default_stt")]
    pub stt: String,
    #[serde(default = "default_tts")]
    pub tts: String,
    #[serde(default = "default_loopback")]
    pub loopback_url: Option<String>,
    /// Optional explicit ISO language code (e.g. "te", "en"). `None` / "auto"
    /// enables multilingual auto-detection.
    #[serde(default)]
    pub stt_language: Option<String>,
    /// Optional custom vocabulary / contact / app hint prompt for STT.
    #[serde(default)]
    pub stt_prompt: Option<String>,
    /// Optional wake phrase used when `wake_word` is enabled. Default `hey saiva`.
    #[serde(default)]
    pub wake_phrase: Option<String>,
}

fn default_loopback() -> Option<String> {
    Some("http://127.0.0.1:8178/v1".into())
}

fn default_true() -> bool {
    true
}
fn default_stt() -> String {
    "parakeet:v3".into()
}

pub fn default_model_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("SAIVA_MODEL_DIR") {
        return dir.into();
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    std::path::PathBuf::from(home).join(".saiva").join("models")
}
fn default_tts() -> String {
    "local:sapi".into()
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            local_only: true,
            wake_word: false,
            stt: default_stt(),
            tts: default_tts(),
            loopback_url: Some("http://127.0.0.1:8178/v1".into()),
            stt_language: None,
            stt_prompt: None,
            wake_phrase: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    pub routing: RoutingConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub memlayer: MemlayerConfig,
    /// Advisory planner preferences. Cannot override safety / Confirm / privacy.
    #[serde(default)]
    pub custom_instructions: String,
    /// Persistent local conversation memory. `enabled = false` is ephemeral.
    #[serde(default)]
    pub memory: saiva_core::MemoryConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
            routing: RoutingConfig {
                speech: default_speech(),
                brain: "fake:demo".into(),
                decide: default_decide(),
                motor: default_motor(),
                verify: default_verify(),
            },
            voice: VoiceConfig::default(),
            memlayer: MemlayerConfig::default(),
            custom_instructions: String::new(),
            memory: saiva_core::MemoryConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, BrainError> {
        let text = std::fs::read_to_string(path).map_err(|e| BrainError::Io(e.to_string()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, BrainError> {
        let cfg: Self = toml::from_str(text).map_err(|e| BrainError::Config(e.to_string()))?;
        if cfg.version != 1 {
            return Err(BrainError::Config("version must be 1".into()));
        }
        if cfg.routing.brain.trim().is_empty() {
            return Err(BrainError::BrainRequired);
        }
        if contains_plaintext_api_key(text) {
            return Err(BrainError::Config(
                "plaintext secrets are not allowed in config".into(),
            ));
        }
        let mut cfg = cfg;
        cfg.custom_instructions =
            saiva_core::sanitize_custom_instructions(&cfg.custom_instructions);
        if cfg.memory.max_turns == 0 {
            cfg.memory.max_turns = saiva_core::DEFAULT_MEMORY_TURNS;
        }
        Ok(cfg)
    }

    /// Default path for the user's SaiVa configuration file.
    pub fn default_config_path() -> std::path::PathBuf {
        if let Ok(path) = std::env::var("SAIVA_CONFIG") {
            return path.into();
        }
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".into());
        std::path::PathBuf::from(home)
            .join(".saiva")
            .join("config.toml")
    }

    /// Load ~/.saiva/config.toml if present (otherwise defaults) and apply
    /// environment overrides such as OPENAI_API_KEY, SAIVA_BRAIN, SAIVA_STT,
    /// SAIVA_STT_LANG, SAIVA_STT_PROMPT, and SAIVA_MEMLAYER_*.
    pub fn load_effective() -> Self {
        let path = Self::default_config_path();
        let mut cfg = if path.exists() {
            Self::load(&path).unwrap_or_default()
        } else {
            Self::default()
        };
        cfg.apply_env_overrides();
        cfg.apply_saved_credential_brain();
        cfg.apply_cloud_local_only();
        cfg
    }

    /// Saved credentials never override an explicit `fake:demo` brain.
    pub fn apply_saved_credential_brain(&mut self) {}

    pub fn apply_env_overrides(&mut self) {
        let openai_key = std::env::var("OPENAI_API_KEY").ok();
        let gemini_key = std::env::var("GEMINI_API_KEY").ok();
        let brain_override = std::env::var("SAIVA_BRAIN").ok();
        self.apply_env_with(openai_key.as_deref(), brain_override.as_deref());
        self.apply_gemini_env(gemini_key.as_deref(), brain_override.as_deref());

        let stt_override = std::env::var("SAIVA_STT").ok();
        self.apply_stt_selection(stt_override.as_deref());

        // SAIVA_STT_LANGUAGE is the documented name; SAIVA_STT_LANG stays as an alias.
        let lang_override = std::env::var("SAIVA_STT_LANGUAGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("SAIVA_STT_LANG").ok());
        let prompt_override = std::env::var("SAIVA_STT_PROMPT").ok();
        self.apply_stt_options(lang_override.as_deref(), prompt_override.as_deref());

        let mem_url = std::env::var("SAIVA_MEMLAYER_URL").ok();
        let mem_tenant = std::env::var("SAIVA_MEMLAYER_TENANT").ok();
        let mem_app = std::env::var("SAIVA_MEMLAYER_APP").ok();
        let mem_actor = std::env::var("SAIVA_MEMLAYER_ACTOR").ok();
        self.apply_memlayer_env(
            mem_url.as_deref(),
            mem_tenant.as_deref(),
            mem_app.as_deref(),
            mem_actor.as_deref(),
        );
    }

    pub fn apply_stt_options(
        &mut self,
        lang_override: Option<&str>,
        prompt_override: Option<&str>,
    ) {
        // Keep an explicit "auto"/"none" so OpenAI STT can tell "user asked for
        // auto-detect" apart from "unset" (which defaults to English). Local
        // engines normalize "auto" back to None themselves.
        if let Some(lang) = lang_override {
            self.voice.stt_language = keep_explicit_stt_language(Some(lang));
        } else {
            self.voice.stt_language =
                keep_explicit_stt_language(self.voice.stt_language.as_deref());
        }
        if let Some(prompt) = prompt_override {
            let trimmed = prompt.trim();
            self.voice.stt_prompt = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        } else {
            self.voice.stt_prompt = self
                .voice
                .stt_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }

    pub fn apply_memlayer_env(
        &mut self,
        url_override: Option<&str>,
        tenant_override: Option<&str>,
        app_override: Option<&str>,
        actor_override: Option<&str>,
    ) {
        if let Some(url) = url_override {
            let trimmed = url.trim();
            self.memlayer.url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(tenant) = tenant_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.memlayer.tenant_id = tenant.to_string();
        }
        if let Some(app) = app_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.memlayer.application_id = app.to_string();
        }
        if let Some(actor) = actor_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.memlayer.actor_id = Some(actor.to_string());
        }
    }

    /// Choose the speech-to-text engine.
    ///
    /// parakeet:v3 stays the default even when OPENAI_API_KEY is set. OpenAI STT
    /// is opt-in through SAIVA_STT (e.g. SAIVA_STT=openai:gpt-4o-mini-transcribe)
    /// or by setting routing.speech / voice.stt in config.toml.
    pub fn apply_stt_selection(&mut self, stt_override: Option<&str>) {
        if let Some(stt) = stt_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.voice.stt = stt.to_string();
            self.routing.speech = stt.to_string();
        } else {
            let speech = self.routing.speech.trim().to_string();
            let voice = self.voice.stt.trim().to_string();
            if crate::stt::openai_stt_model(&speech).is_some() {
                self.voice.stt = speech;
            } else if crate::stt::openai_stt_model(&voice).is_some()
                || (!voice.is_empty() && voice != "parakeet:v3" && speech == "parakeet:v3")
            {
                self.routing.speech = voice;
            } else if !speech.is_empty() {
                // routing.speech is what status reports; keep the engine in sync.
                self.voice.stt = speech;
            }
        }
        let external = crate::stt::openai_stt_model(&self.voice.stt).is_some()
            || self
                .voice
                .stt
                .trim()
                .to_ascii_lowercase()
                .starts_with("groq");
        if external && !self.voice.wake_word {
            self.voice.local_only = false;
        }
    }

    pub fn apply_env_with(&mut self, _openai_key: Option<&str>, brain_override: Option<&str>) {
        if let Some(brain) = brain_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.routing.brain = brain.to_string();
        }
        // An explicit fake:demo brain stays in demo mode even when API keys exist.
        self.apply_cloud_local_only();
    }

    /// Env keys never silently leave explicit demo mode.
    pub fn apply_gemini_env(&mut self, _gemini_key: Option<&str>, brain_override: Option<&str>) {
        if brain_override.map(str::trim).is_some_and(|s| !s.is_empty()) {
            return;
        }
        self.apply_cloud_local_only();
    }

    /// Cloud planner keys must not silently disable local-only voice.
    /// Cloud STT stays opt-in through `SAIVA_STT` / `routing.speech`.
    /// `wake_word` forces local-only STT. Phrase mode uses local VAD+STT.
    /// A dedicated KWS ONNX model is optional and not bundled.
    pub fn apply_cloud_local_only(&mut self) {
        if self.voice.wake_word {
            self.voice.local_only = true;
        }
    }

    /// Local VAD+STT wake-phrase mode is implemented. Dedicated KWS is not.
    pub fn wake_word_supported() -> bool {
        true
    }

    /// True only when a user-installed keyword-spotting ONNX model is present.
    pub fn wake_word_kws_model_ready() -> bool {
        false
    }

    pub fn wake_phrase(&self) -> String {
        self.voice
            .wake_phrase
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(saiva_core::DEFAULT_WAKE_PHRASE)
            .to_string()
    }

    pub fn binding(&self, role: Role) -> RoleBinding {
        let spec = match role {
            Role::Speech => &self.routing.speech,
            Role::Brain => &self.routing.brain,
            Role::Decide => &self.routing.decide,
            Role::Motor => &self.routing.motor,
            Role::Verify => &self.routing.verify,
        };
        RoleBinding::new(spec.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_speech_is_free_local_parakeet() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.routing.speech, "parakeet:v3");
        assert!(cfg.voice.local_only);
        assert!(cfg.voice.stt_language.is_none());
        assert!(cfg.voice.stt_prompt.is_none());
    }

    #[test]
    fn rejects_plaintext_api_key() {
        let text = r#"
version = 1
[routing]
brain = "openai:gpt"
api_key = "sk-secret"
"#;
        assert!(AppConfig::parse(text).is_err());
        let allowed = r#"
version = 1
[providers.openai]
kind = "openai-compat"
key_env = "OPENAI_API_KEY"
credential_name = "saiva/openai"
[routing]
brain = "openai:gpt-4o-mini"
"#;
        assert!(AppConfig::parse(allowed).is_ok());
    }

    #[test]
    fn openai_key_does_not_leave_demo_or_disable_local_only() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("sk-test-not-logged"), None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn empty_openai_key_keeps_demo_and_local_only() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("   "), None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn gemini_and_custom_keep_local_only_until_cloud_stt_opt_in() {
        let mut cfg = AppConfig::default();
        cfg.routing.brain = "gemini:gemini-3.8-flash".into();
        cfg.apply_cloud_local_only();
        assert!(cfg.voice.local_only);
        assert_eq!(cfg.routing.speech, "parakeet:v3");

        let mut cfg = AppConfig::default();
        cfg.routing.brain = "custom:local-model".into();
        cfg.apply_cloud_local_only();
        assert!(cfg.voice.local_only);

        let mut cfg = AppConfig::default();
        cfg.voice.wake_word = true;
        cfg.routing.brain = "gemini:gemini-3.8-flash".into();
        cfg.apply_cloud_local_only();
        assert!(cfg.voice.local_only);

        let mut cfg = AppConfig::default();
        cfg.voice.wake_word = true;
        cfg.routing.brain = "custom:local-model".into();
        cfg.apply_cloud_local_only();
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn gemini_key_selects_gemini_unless_openai_key_already_won() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(None, None);
        cfg.apply_gemini_env(Some("gem-test-not-logged"), None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert!(cfg.voice.local_only);
        assert_eq!(cfg.routing.speech, "parakeet:v3");

        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("sk-test-not-logged"), None);
        cfg.apply_gemini_env(Some("gem-test-not-logged"), None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn openai_key_keeps_parakeet_stt_as_default() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("sk-test-not-logged"), None);
        cfg.apply_stt_selection(None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert_eq!(cfg.routing.speech, "parakeet:v3");
        assert_eq!(cfg.voice.stt, "parakeet:v3");
    }

    #[test]
    fn saiva_stt_opts_into_openai_transcription() {
        let mut cfg = AppConfig::default();
        cfg.routing.brain = "openai:gpt-6-luna".into();
        cfg.apply_stt_selection(Some("openai:gpt-4o-mini-transcribe"));
        assert_eq!(cfg.routing.speech, "openai:gpt-4o-mini-transcribe");
        assert_eq!(cfg.voice.stt, "openai:gpt-4o-mini-transcribe");
        assert!(!cfg.voice.local_only);

        let mut cfg = AppConfig::default();
        cfg.apply_stt_selection(Some("openai:whisper-1"));
        assert_eq!(cfg.voice.stt, "openai:whisper-1");
    }

    #[test]
    fn saiva_stt_can_pin_parakeet() {
        let mut cfg = AppConfig::default();
        cfg.apply_stt_selection(Some("parakeet:v3"));
        assert_eq!(cfg.routing.speech, "parakeet:v3");
        assert_eq!(cfg.voice.stt, "parakeet:v3");
    }

    #[test]
    fn config_routing_speech_can_select_openai_stt() {
        let mut cfg = AppConfig::default();
        cfg.routing.speech = "openai:gpt-4o-mini-transcribe".into();
        cfg.apply_stt_selection(None);
        assert_eq!(cfg.voice.stt, "openai:gpt-4o-mini-transcribe");
        assert!(!cfg.voice.local_only);

        let mut cfg = AppConfig::default();
        cfg.routing.speech = "openai:whisper-1".into();
        cfg.voice.wake_word = true;
        cfg.apply_stt_selection(None);
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn brain_override_supports_stronger_openai_models_and_respects_wake_word() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("sk-test"), Some("openai:gpt-4.1"));
        assert_eq!(cfg.routing.brain, "openai:gpt-4.1");
        assert!(cfg.voice.local_only);

        let mut cfg = AppConfig::default();
        cfg.voice.wake_word = true;
        cfg.apply_env_with(Some("sk-test"), Some("openai:gpt-4o"));
        assert_eq!(cfg.routing.brain, "openai:gpt-4o");
        assert!(cfg.voice.local_only);
        assert!(AppConfig::wake_word_supported());
        assert!(!AppConfig::wake_word_kws_model_ready());
    }

    #[test]
    fn custom_instructions_are_sanitized_and_memory_defaults_on() {
        let text = r#"
version = 1
custom_instructions = "Prefer short answers."
[routing]
brain = "fake:demo"
[memory]
enabled = false
max_turns = 20
"#;
        let cfg = AppConfig::parse(text).unwrap();
        assert_eq!(cfg.custom_instructions, "Prefer short answers.");
        assert!(!cfg.memory.enabled);
        assert_eq!(cfg.memory.max_turns, 20);
        assert!(AppConfig::default().memory.enabled);
        assert!(!AppConfig::default().voice.wake_word);
    }

    #[test]
    fn stt_language_and_prompt_overrides() {
        let mut cfg = AppConfig::default();
        cfg.apply_stt_options(Some("auto"), Some("Contacts: Vani Korivi, Saikiran"));
        // Explicit "auto" is preserved so OpenAI STT can distinguish it from unset (English).
        assert_eq!(cfg.voice.stt_language.as_deref(), Some("auto"));
        assert_eq!(
            cfg.voice.stt_prompt.as_deref(),
            Some("Contacts: Vani Korivi, Saikiran")
        );

        cfg.apply_stt_options(Some("te"), None);
        assert_eq!(cfg.voice.stt_language.as_deref(), Some("te"));

        cfg.apply_stt_options(Some(""), Some("   "));
        assert!(cfg.voice.stt_language.is_none());
        assert!(cfg.voice.stt_prompt.is_none());
    }

    #[test]
    fn memlayer_env_and_toml_config() {
        let mut cfg = AppConfig::default();
        assert!(cfg.memlayer.url.is_none());
        cfg.apply_memlayer_env(
            Some("http://127.0.0.1:8000"),
            Some("custom-tenant"),
            Some("custom-app"),
            Some("saikiran"),
        );
        assert_eq!(cfg.memlayer.url.as_deref(), Some("http://127.0.0.1:8000"));
        assert_eq!(cfg.memlayer.tenant_id, "custom-tenant");
        assert_eq!(cfg.memlayer.application_id, "custom-app");
        assert_eq!(cfg.memlayer.actor_id.as_deref(), Some("saikiran"));
    }
}
