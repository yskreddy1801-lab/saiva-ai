use std::fmt;

use serde::{Deserialize, Serialize};

/// Role assigned to an enrolled speaker voiceprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerRole {
    /// Full access (subject to standard SafetyGate and physical HUD Confirm).
    Owner,
    /// Observe, query, and safe non-destructive actions; sensitive actions require Owner.
    Guest,
    /// Observe and query only; desktop input commands are denied.
    ReadOnly,
}

impl SpeakerRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" | "admin" => Some(Self::Owner),
            "guest" | "user" => Some(Self::Guest),
            "readonly" | "read_only" | "read-only" | "observer" => Some(Self::ReadOnly),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Guest => "guest",
            Self::ReadOnly => "read_only",
        }
    }
}

impl fmt::Display for SpeakerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Verified speaker identity attached to the current voice turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSpeaker {
    pub id: String,
    pub name: String,
    pub role: SpeakerRole,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_role_aliases() {
        assert_eq!(SpeakerRole::parse("owner"), Some(SpeakerRole::Owner));
        assert_eq!(SpeakerRole::parse("Guest"), Some(SpeakerRole::Guest));
        assert_eq!(SpeakerRole::parse("readonly"), Some(SpeakerRole::ReadOnly));
        assert_eq!(SpeakerRole::parse("read_only"), Some(SpeakerRole::ReadOnly));
        assert_eq!(SpeakerRole::parse("read-only"), Some(SpeakerRole::ReadOnly));
        assert_eq!(SpeakerRole::parse("unknown"), None);
    }
}
