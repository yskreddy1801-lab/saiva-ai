use serde::{Deserialize, Serialize};

use crate::session::SessionState;

/// Skydive-like floating HUD pill states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudPill {
    Idle,
    Listening,
    Thinking,
    Acting,
    Confirm,
    Paused,
}

impl HudPill {
    pub fn from_session(state: SessionState) -> Self {
        match state {
            SessionState::Idle | SessionState::Stopped => Self::Idle,
            SessionState::Listening => Self::Listening,
            SessionState::Thinking => Self::Thinking,
            SessionState::Acting => Self::Acting,
            SessionState::Confirming => Self::Confirm,
            SessionState::Paused => Self::Paused,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Listening => "Listening",
            Self::Thinking => "Thinking",
            Self::Acting => "Acting",
            Self::Confirm => "Confirm",
            Self::Paused => "Paused",
        }
    }

    pub fn all() -> [Self; 6] {
        [
            Self::Idle,
            Self::Listening,
            Self::Thinking,
            Self::Acting,
            Self::Confirm,
            Self::Paused,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionState;

    #[test]
    fn pill_covers_skydive_like_states() {
        let labels: Vec<_> = HudPill::all().into_iter().map(HudPill::label).collect();
        assert_eq!(
            labels,
            [
                "Idle",
                "Listening",
                "Thinking",
                "Acting",
                "Confirm",
                "Paused"
            ]
        );
        assert_eq!(
            HudPill::from_session(SessionState::Confirming),
            HudPill::Confirm
        );
        assert_eq!(HudPill::from_session(SessionState::Stopped), HudPill::Idle);
    }
}

/// Visual target / cursor cue drawn on the capture-excluded HUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetCue {
    pub x: i32,
    pub y: i32,
    pub label: String,
}
