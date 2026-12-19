use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::BrainError;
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
        if text.to_ascii_lowercase().contains("api_key")
            && !text.to_ascii_lowercase().contains("api_key_env")
        {
            return Err(BrainError::Config(
                "plaintext secrets are not allowed in config".into(),
            ));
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
        std::path::PathBuf::from(home).join(".saiva").join("config.toml")
    }

    /// Load ~/.saiva/config.toml if present (otherwise defaults) and apply
    /// environment overrides such as OPENAI_API_KEY and SAIVA_BRAIN.
    pub fn load_effective() -> Self {
        let path = Self::default_config_path();
        let mut cfg = if path.exists() {
            Self::load(&path).unwrap_or_default()
        } else {
            Self::default()
        };
        cfg.apply_env_overrides();
        cfg
    }

    pub fn apply_env_overrides(&mut self) {
        let openai_key = std::env::var("OPENAI_API_KEY").ok();
        let brain_override = std::env::var("SAIVA_BRAIN").ok();
        self.apply_env_with(openai_key.as_deref(), brain_override.as_deref());
    }

    pub fn apply_env_with(
        &mut self,
        openai_key: Option<&str>,
        brain_override: Option<&str>,
    ) {
        if let Some(brain) = brain_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.routing.brain = brain.to_string();
        } else if self.routing.brain == "fake:demo"
            && openai_key.is_some_and(|k| !k.trim().is_empty())
        {
            self.routing.brain = "openai:gpt-4o-mini".into();
        }
        let provider = self.binding(Role::Brain).provider().to_string();
        if matches!(
            provider.as_str(),
            "openai" | "openrouter" | "groq" | "deepseek"
        ) && !self.voice.wake_word
        {
            self.voice.local_only = false;
        }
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
    }

    #[test]
    fn openai_key_auto_selects_gpt_4o_mini_and_enables_external_provider() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("sk-test-not-logged"), None);
        assert_eq!(cfg.routing.brain, "openai:gpt-4o-mini");
        assert!(!cfg.voice.local_only);
    }

    #[test]
    fn empty_openai_key_keeps_demo_and_local_only() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_with(Some("   "), None);
        assert_eq!(cfg.routing.brain, "fake:demo");
        assert!(cfg.voice.local_only);
    }

    #[test]
    fn brain_override_respects_wake_word_local_only() {
        let mut cfg = AppConfig::default();
        cfg.voice.wake_word = true;
        cfg.apply_env_with(Some("sk-test"), Some("openai:gpt-4o"));
        assert_eq!(cfg.routing.brain, "openai:gpt-4o");
        assert!(cfg.voice.local_only);
    }
}
