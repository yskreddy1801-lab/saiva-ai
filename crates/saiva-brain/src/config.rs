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
}
