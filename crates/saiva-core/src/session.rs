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
            self.takeover.resume();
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
            self.state = SessionState::Listening;
        }
    }

    /// Process a global physical hook event. Moving the mouse or typing while
    /// Listening or Idle does not auto-pause the assistant; human takeover only
    /// pauses while the agent is actively executing desktop actions (Acting).
    /// Double-Escape always triggers a hard stop.
    pub fn handle_hook_event(&mut self, event: &crate::TakeoverEvent) -> crate::takeover::TakeoverAction {
        match event {
            crate::TakeoverEvent::Escape => {
                let action = self.takeover.on_event(event);
                match action {
                    crate::takeover::TakeoverAction::HardStop => {
                        self.stop();
                        action
                    }
                    crate::takeover::TakeoverAction::Pause => {
                        if self.state == SessionState::Acting {
                            self.pause();
                            action
                        } else {
                            // Keep last_esc for double-Esc detection without locking paused.
                            self.takeover.resume();
                            crate::takeover::TakeoverAction::None
                        }
                    }
                    crate::takeover::TakeoverAction::None => crate::takeover::TakeoverAction::None,
                }
            }
            crate::TakeoverEvent::PhysicalKey { .. }
            | crate::TakeoverEvent::PhysicalPointer { .. } => {
                if self.state == SessionState::Acting {
                    let action = self.takeover.on_event(event);
                    if action == crate::takeover::TakeoverAction::Pause {
                        self.pause();
                    }
                    action
                } else {
                    crate::takeover::TakeoverAction::None
                }
            }
            crate::TakeoverEvent::SyntheticIgnored => crate::takeover::TakeoverAction::None,
        }
    }

    pub fn stop(&mut self) {
        self.state = SessionState::Stopped;
        self.gate.pending_confirm = None;
        self.pending_command = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::takeover::TakeoverAction; use crate::TakeoverEvent;

    #[test]
    fn mouse_move_while_listening_or_idle_does_not_pause() {
        let mut s = Session::new(ExecutionMode::DryRun);
        s.listen();
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 100, y: 200 }),
            TakeoverAction::None
        );
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalKey { key: "65".into() }),
            TakeoverAction::None
        );
        assert_eq!(s.state, SessionState::Listening);
        assert!(!s.takeover.paused());

        // While actively Acting, physical pointer pauses for human takeover.
        s.state = SessionState::Acting;
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 105, y: 205 }),
            TakeoverAction::Pause
        );
        assert_eq!(s.state, SessionState::Paused);
        assert!(s.takeover.paused());
    }

    #[test]
    fn listen_and_resume_clear_paused_state() {
        let mut s = Session::new(ExecutionMode::DryRun);
        s.pause();
        assert_eq!(s.state, SessionState::Paused);
        s.resume();
        assert_eq!(s.state, SessionState::Listening);
        assert!(!s.takeover.paused());

        s.pause();
        s.listen();
        assert_eq!(s.state, SessionState::Listening);
        assert!(!s.takeover.paused());
    }

    #[test]
    fn double_escape_still_hard_stops_while_listening() {
        let mut s = Session::new(ExecutionMode::DryRun);
        s.listen();
        assert_eq!(s.handle_hook_event(&TakeoverEvent::Escape), TakeoverAction::None);
        assert_eq!(s.state, SessionState::Listening);
        assert_eq!(s.handle_hook_event(&TakeoverEvent::Escape), TakeoverAction::HardStop);
        assert_eq!(s.state, SessionState::Stopped);
    }
}
