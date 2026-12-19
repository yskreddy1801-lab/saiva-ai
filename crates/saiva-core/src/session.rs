use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::mode::ExecutionMode;
use crate::safety::SafetyGate;
use crate::takeover::TakeoverMonitor;

/// Maximum number of recent turns retained in rolling short-term session memory.
pub const MAX_SESSION_MEMORY_TURNS: usize = 12;

/// Compact summary of one completed user turn stored in short-term session memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnMemory {
    pub user_text: String,
    pub active_window: Option<String>,
    pub actions: Vec<String>,
    pub note: Option<String>,
}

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
    pub memory: VecDeque<TurnMemory>,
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
            memory: VecDeque::new(),
        }
    }

    /// Append a completed turn to rolling short-term session memory (max 12 turns).
    pub fn record_turn(&mut self, turn: TurnMemory) {
        self.memory.push_back(turn);
        while self.memory.len() > MAX_SESSION_MEMORY_TURNS {
            self.memory.pop_front();
        }
    }

    /// Clear all stored short-term session memory.
    pub fn clear_memory(&mut self) {
        self.memory.clear();
    }

    /// Format recent session turns into a concise block for the AI planner prompt.
    pub fn format_memory_context(&self) -> String {
        if self.memory.is_empty() {
            return String::new();
        }
        let mut lines = Vec::with_capacity(self.memory.len() + 1);
        lines.push("Recent session history (oldest to newest):".to_string());
        for (i, turn) in self.memory.iter().enumerate() {
            let mut parts = vec![format!("User: {:?}", turn.user_text)];
            if let Some(win) = turn.active_window.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(format!("Window: {win}"));
            }
            if !turn.actions.is_empty() {
                parts.push(format!("Actions: {}", turn.actions.join("; ")));
            }
            if let Some(note) = turn.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(format!("Outcome: {note}"));
            }
            lines.push(format!("{}. {}", i + 1, parts.join(" | ")));
        }
        lines.join("\n")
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
    use crate::takeover::TakeoverAction;
    use crate::TakeoverEvent;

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

    #[test]
    fn rolling_session_memory_caps_at_twelve_and_formats_history() {
        let mut s = Session::new(ExecutionMode::DryRun);
        assert!(s.format_memory_context().is_empty());

        for i in 1..=15 {
            s.record_turn(TurnMemory {
                user_text: format!("turn {i}"),
                active_window: Some(format!("Window {i}")),
                actions: vec![format!("ok: action {i}")],
                note: Some(format!("done {i}")),
            });
        }
        assert_eq!(s.memory.len(), MAX_SESSION_MEMORY_TURNS);
        assert_eq!(s.memory.front().unwrap().user_text, "turn 4");
        assert_eq!(s.memory.back().unwrap().user_text, "turn 15");

        let ctx = s.format_memory_context();
        assert!(ctx.contains("Recent session history"));
        assert!(!ctx.contains("turn 3"));
        assert!(ctx.contains("turn 4"));
        assert!(ctx.contains("Window: Window 15"));
        assert!(ctx.contains("ok: action 15"));
        assert!(ctx.contains("Outcome: done 15"));

        s.clear_memory();
        assert!(s.memory.is_empty());
        assert!(s.format_memory_context().is_empty());
    }
}
