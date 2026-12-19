use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Speech,
    Brain,
    Decide,
    Motor,
    Verify,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Speech => "speech",
            Self::Brain => "brain",
            Self::Decide => "decide",
            Self::Motor => "motor",
            Self::Verify => "verify",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleBinding {
    pub spec: String,
}

impl RoleBinding {
    pub fn new(spec: impl Into<String>) -> Self {
        Self { spec: spec.into() }
    }

    pub fn provider(&self) -> &str {
        self.spec.split(':').next().unwrap_or(&self.spec)
    }

    pub fn model(&self) -> &str {
        self.spec.split_once(':').map(|(_, m)| m).unwrap_or("")
    }

    pub fn is_local(&self) -> bool {
        matches!(
            self.provider(),
            "local" | "parakeet" | "whisper" | "canary" | "whisper-local" | "openai-stt" | "fake"
        )
    }
}
