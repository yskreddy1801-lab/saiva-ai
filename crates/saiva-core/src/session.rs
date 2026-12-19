use serde::{Deserialize, Serialize};

use crate::mode::ExecutionMode;
use crate::safety::SafetyGate;
use crate::takeover::TakeoverMonitor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Listening,
    Thinking,
    Acting,
    Paused,
    Confirming,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub state: SessionState,
    pub mode: ExecutionMode,
    pub revision: u64,
    pub last_command: Option<String>,
    pub pending_confirm: Option<String>,
    pub onboarding: bool,
    pub last_transcript: Option<String>,
    pub pill: String,
}

pub const ONBOARDING_PROMPT: &str =
    "SaiVa is ready. Speak a command — try “scroll down”. Voice stays local by default; no paid API key is required.";

pub struct Session {
    pub state: SessionState,
    pub mode: ExecutionMode,
    pub revision: u64,
    pub last_command: Option<String>,
    pub gate: SafetyGate,
    pub takeover: TakeoverMonitor,
    pub focused_id: Option<u32>,
    pub onboarding: bool,
    pub last_transcript: Option<String>,
    pub pending_command: Option<saiva_protocol::Command>,
}

impl Session {
    pub fn new(mode: ExecutionMode) -> Self {
        Self {
            state: SessionState::Idle,
            mode,
            revision: 0,
            last_command: None,
            gate: SafetyGate::default(),
            takeover: TakeoverMonitor::new(),
            focused_id: None,
            onboarding: false,
            last_transcript: None,
            pending_command: None,
        }
    }

    /// Voice-first first-run: greet locally and enter Listening.
    pub fn begin_onboarding(&mut self) {
        if self.state != SessionState::Stopped {
            self.onboarding = true;
            self.state = SessionState::Listening;
            self.bump();
        }
    }

    pub fn complete_onboarding(&mut self) {
        self.onboarding = false;
        self.bump();
    }

    pub fn bump(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    pub fn status(&self) -> SessionStatus {
        SessionStatus {
            state: self.state,
            mode: self.mode,
            revision: self.revision,
            last_command: self.last_command.clone(),
            pending_confirm: self.gate.pending_confirm.clone(),
            onboarding: self.onboarding,
            last_transcript: self.last_transcript.clone(),
            pill: self.hud_pill().label().to_string(),
        }
    }

    pub fn hud_pill(&self) -> crate::HudPill {
        crate::HudPill::from_session(self.state)
    }

    pub fn listen(&mut self) {
        if self.state != SessionState::Stopped {
            self.state = SessionState::Listening;
        }
    }

    pub fn think(&mut self) {
        if self.state != SessionState::Stopped && self.state != SessionState::Paused {
            self.state = SessionState::Thinking;
        }
    }

    /// Instant barge-in: user speech interrupts playback and acting.
    pub fn barge_in(&mut self) {
        if self.state != SessionState::Stopped {
            self.state = SessionState::Listening;
        }
    }

    pub fn pause(&mut self) {
        if self.state != SessionState::Stopped {
            self.state = SessionState::Paused;
            self.takeover.on_event(&crate::TakeoverEvent::PhysicalKey {
                key: "pause".into(),
            });
        }
    }

    pub fn resume(&mut self) {
        if self.state == SessionState::Paused {
            self.takeover.resume();
            self.state = SessionState::Idle;
        }
    }

    pub fn stop(&mut self) {
        self.state = SessionState::Stopped;
        self.gate.pending_confirm = None;
        self.pending_command = None;
    }
}
