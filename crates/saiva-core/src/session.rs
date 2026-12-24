use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::audit::AuditLogger;
use crate::mode::ExecutionMode;
use crate::policy::AppPolicyEngine;
use crate::safety::SafetyGate;
use crate::speaker::ActiveSpeaker;
use crate::takeover::TakeoverMonitor;

/// Maximum number of recent turns retained in rolling short-term session memory.
pub const MAX_SESSION_MEMORY_TURNS: usize = 12;

/// Quiet period after a physical human takeover during Acting before hands-free
/// voice listening automatically resumes (Skydive-style yield & resume).
pub const TAKEOVER_YIELD_RESUME_MS: u64 = 1_800;

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_session_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("saiva-{ts}-{seq}")
}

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
    pub voice_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_speaker: Option<ActiveSpeaker>,
}

pub const ONBOARDING_PROMPT: &str =
    "SaiVa is ready. Speak a command — try “scroll down”. Voice stays local by default; no paid API key is required.";

pub struct Session {
    pub session_id: String,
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
    /// Name and role of the `#N` element the user was asked to Confirm.
    pub pending_target: Option<(String, String)>,
    /// Window state the current plan was made against (see action preflight).
    pub observation: Option<crate::WindowObservation>,
    pub memory: VecDeque<TurnMemory>,
    /// True while continuous hands-free voice mode is enabled.
    pub voice_active: bool,
    /// When paused due to physical takeover during Acting in hands-free mode,
    /// auto-resume Listening once this quiet-period deadline is reached.
    pub yield_resume_at: Option<Instant>,
    /// Opt-in Skydive visual controls & smooth gesture flags (default all OFF).
    pub gesture_config: crate::GestureConfig,
    /// Verified speaker identity for the active voice turn (when voice auth is enabled).
    pub active_speaker: Option<ActiveSpeaker>,
    /// Opt-in per-app privacy & permission policy engine (default OFF).
    pub policy: AppPolicyEngine,
    /// Opt-in local structured JSONL audit log (default OFF).
    pub audit: AuditLogger,
    /// Shared with input / STT / HUD so Stop can interrupt in-flight work.
    pub cancel: crate::WorkCancel,
    /// Mid-task steer queue. Confirming never drains this as approval.
    pub steers: crate::steer::SteerQueue,
    /// Goal of the in-flight or paused task.
    pub task_goal: Option<String>,
    /// Snapshot taken when the user takes over mouse/keyboard during Acting.
    pub task_snapshot: Option<crate::task_snapshot::TaskSnapshot>,
    /// Live target recorded when the current plan step started.
    pub planned_target: Option<crate::live_safety::LiveTarget>,
    /// Adaptive keyframe stream for the current turn.
    pub live_screen: crate::live_screen::AdaptiveKeyframeStream,
    /// True while waiting for the opt-in wake phrase (not command listening).
    pub wake_waiting: bool,
    /// Sanitized custom instructions injected into planner prompts.
    pub custom_instructions: String,
    /// Persistent memory enabled (false = ephemeral).
    pub memory_enabled: bool,
    /// True only while `run_turn` is actually executing a planner/executor turn.
    /// `SessionState::Thinking` alone is not enough: VoiceGate sets Thinking as
    /// soon as an utterance ends, before `run_turn` starts.
    pub turn_in_flight: bool,
    /// After a physical Confirm approval, resume the saved `task_goal` with a
    /// fresh observe/plan loop instead of dropping the rest of the request.
    pub resume_goal_after_confirm: bool,
}

impl Session {
    pub fn new(mode: ExecutionMode) -> Self {
        Self {
            session_id: next_session_id(),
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
            pending_target: None,
            observation: None,
            memory: VecDeque::new(),
            voice_active: false,
            yield_resume_at: None,
            gesture_config: crate::GestureConfig::default(),
            active_speaker: None,
            policy: AppPolicyEngine::disabled(),
            audit: AuditLogger::disabled(),
            cancel: crate::WorkCancel::new(),
            steers: crate::steer::SteerQueue::new(8),
            task_goal: None,
            task_snapshot: None,
            planned_target: None,
            live_screen: crate::live_screen::AdaptiveKeyframeStream::new(
                crate::live_screen::FrameStreamConfig::default(),
            ),
            wake_waiting: false,
            custom_instructions: String::new(),
            memory_enabled: true,
            turn_in_flight: false,
            resume_goal_after_confirm: false,
        }
    }

    /// Format the verified active speaker (name + role) for audit log attribution.
    pub fn speaker_audit_label(&self) -> Option<String> {
        self.active_speaker
            .as_ref()
            .map(|s| format!("{} ({})", s.name, s.role))
    }

    /// Create a session with explicit opt-in policy engine and audit logger.
    pub fn with_runtime_controls(
        mode: ExecutionMode,
        policy: AppPolicyEngine,
        audit: AuditLogger,
    ) -> Self {
        let mut session = Self::new(mode);
        session.policy = policy;
        session.audit = audit;
        session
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
            if let Some(win) = turn
                .active_window
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(format!("Window: {win}"));
            }
            if !turn.actions.is_empty() {
                parts.push(format!("Actions: {}", turn.actions.join("; ")));
            }
            if let Some(note) = turn
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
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
            self.voice_active = true;
            self.yield_resume_at = None;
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
            voice_active: self.voice_active,
            active_speaker: self.active_speaker.clone(),
        }
    }

    pub fn hud_pill(&self) -> crate::HudPill {
        crate::HudPill::from_session(self.state)
    }

    pub fn listen(&mut self) {
        // Listen is an explicit user action and may recover from Stopped.
        self.cancel.clear();
        self.takeover.resume();
        self.voice_active = true;
        self.yield_resume_at = None;
        self.state = SessionState::Listening;
    }

    pub fn think(&mut self) {
        if !matches!(
            self.state,
            SessionState::Stopped | SessionState::Paused | SessionState::Confirming
        ) {
            self.state = SessionState::Thinking;
        }
    }

    /// Instant barge-in: user speech interrupts playback and pauses any active action.
    /// A pending Confirm card is never cleared by barge-in or a steer.
    pub fn barge_in(&mut self) {
        if self.state == SessionState::Stopped {
            return;
        }
        if self.state == SessionState::Confirming {
            return;
        }
        if self.state == SessionState::Acting {
            self.snapshot_paused_task();
            self.pause();
            return;
        }
        self.voice_active = true;
        self.yield_resume_at = None;
        self.state = SessionState::Listening;
    }

    /// Queue a mid-task steer. While Confirming, the card stays pending.
    pub fn offer_steer(
        &mut self,
        text: &str,
        source: crate::steer::SteerSource,
    ) -> crate::steer::SteerAccept {
        let accept = crate::steer::accept_steer(self.state, text);
        match accept {
            crate::steer::SteerAccept::Queued | crate::steer::SteerAccept::HeldForConfirm => {
                self.steers.push(crate::steer::SteerItem {
                    text: text.trim().to_string(),
                    source,
                });
            }
            _ => {}
        }
        accept
    }

    pub fn snapshot_paused_task(&mut self) {
        let goal = self
            .task_goal
            .clone()
            .or_else(|| self.last_transcript.clone())
            .unwrap_or_default();
        if goal.trim().is_empty() && self.last_command.is_none() {
            return;
        }
        self.task_snapshot = Some(crate::task_snapshot::TaskSnapshot::capture(
            goal,
            self.last_command.clone(),
            format!("state={:?}", self.state),
            self.steers.peek_all(),
            self.format_memory_context(),
        ));
        self.live_screen.pause();
    }

    pub fn take_resume_prompt(&mut self) -> Option<String> {
        self.task_snapshot.take().map(|snap| snap.resume_prompt())
    }

    /// Explicit hard pause (HUD Stop/Pause button, IPC Pause, or voice "pause").
    /// Disables hands-free auto-resume until the user explicitly resumes.
    pub fn pause(&mut self) {
        if self.state != SessionState::Stopped {
            self.cancel.request();
            self.state = SessionState::Paused;
            self.voice_active = false;
            self.yield_resume_at = None;
            self.takeover.on_event(&crate::TakeoverEvent::PhysicalKey {
                key: "pause".into(),
            });
        }
    }

    pub fn resume(&mut self) {
        if matches!(self.state, SessionState::Paused | SessionState::Stopped) {
            self.cancel.clear();
            self.takeover.resume();
            self.voice_active = true;
            self.yield_resume_at = None;
            self.state = SessionState::Listening;
        }
    }

    /// Return to Listening after a voice turn or confirmation finishes, unless
    /// the user explicitly paused/stopped or another confirmation is pending.
    pub fn finish_turn(&mut self) {
        if self.state != SessionState::Confirming {
            self.steers.clear();
            self.resume_goal_after_confirm = false;
        }
        if self.voice_active
            && !matches!(
                self.state,
                SessionState::Stopped | SessionState::Paused | SessionState::Confirming
            )
        {
            self.listen();
        }
    }

    /// Resolve a rejected/cancelled confirmation: return to Listening when
    /// hands-free voice mode is active, otherwise Idle.
    pub fn cancel_confirm(&mut self) {
        self.gate.pending_confirm = None;
        self.pending_command = None;
        self.observation = None;
        self.steers.clear();
        self.resume_goal_after_confirm = false;
        if self.state == SessionState::Confirming {
            if self.voice_active {
                self.listen();
            } else {
                self.state = SessionState::Idle;
            }
        }
    }

    /// Soft yield during physical takeover while Acting: pauses execution right
    /// away, and if hands-free voice mode is active schedules auto-resume after
    /// a quiet period of no user input.
    fn yield_pause(&mut self, now: Instant) {
        if self.state != SessionState::Stopped {
            self.snapshot_paused_task();
            self.state = SessionState::Paused;
            if self.voice_active {
                self.yield_resume_at = Some(now + Duration::from_millis(TAKEOVER_YIELD_RESUME_MS));
            } else {
                self.yield_resume_at = None;
            }
        }
    }

    /// Check whether a physical-takeover yield quiet period has elapsed and
    /// automatically return to Listening if so.
    pub fn poll_yield_resume(&mut self, now: Instant) -> bool {
        if self.state == SessionState::Paused && self.voice_active {
            if let Some(deadline) = self.yield_resume_at {
                if now >= deadline {
                    self.yield_resume_at = None;
                    self.takeover.resume();
                    self.state = SessionState::Listening;
                    return true;
                }
            }
        }
        false
    }

    /// Process a global physical hook event. Moving the mouse or typing while
    /// Listening, Thinking, or Idle does not auto-pause the assistant; human
    /// takeover only pauses while the agent is actively executing desktop
    /// actions (Acting), and auto-resumes Listening after a quiet period in
    /// hands-free mode. Double-Escape always triggers a hard stop.
    pub fn handle_hook_event(
        &mut self,
        event: &crate::TakeoverEvent,
    ) -> crate::takeover::TakeoverAction {
        self.handle_hook_event_at(event, Instant::now())
    }

    pub fn handle_hook_event_at(
        &mut self,
        event: &crate::TakeoverEvent,
        now: Instant,
    ) -> crate::takeover::TakeoverAction {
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
                            self.yield_pause(now);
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
                        self.yield_pause(now);
                    }
                    action
                } else if self.state == SessionState::Paused && self.yield_resume_at.is_some() {
                    // User is still interacting during the yield cooldown; extend quiet window.
                    self.yield_resume_at =
                        Some(now + Duration::from_millis(TAKEOVER_YIELD_RESUME_MS));
                    crate::takeover::TakeoverAction::None
                } else {
                    crate::takeover::TakeoverAction::None
                }
            }
            crate::TakeoverEvent::SyntheticIgnored => crate::takeover::TakeoverAction::None,
        }
    }

    pub fn stop(&mut self) {
        self.cancel.request();
        self.state = SessionState::Stopped;
        self.voice_active = false;
        self.yield_resume_at = None;
        self.gate.pending_confirm = None;
        self.pending_command = None;
        self.pending_target = None;
        self.task_snapshot = None;
        self.task_goal = None;
        self.steers.clear();
        self.live_screen.pause();
        self.wake_waiting = false;
        self.turn_in_flight = false;
        self.resume_goal_after_confirm = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::takeover::TakeoverAction;
    use crate::TakeoverEvent;

    #[test]
    fn mouse_move_while_listening_thinking_or_idle_does_not_pause() {
        let mut s = Session::new(ExecutionMode::DryRun);
        // Idle
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 10, y: 20 }),
            TakeoverAction::None
        );
        assert_eq!(s.state, SessionState::Idle);

        // Listening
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

        // Thinking
        s.think();
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 102, y: 202 }),
            TakeoverAction::None
        );
        assert_eq!(s.state, SessionState::Thinking);
        assert!(!s.takeover.paused());

        // While actively Acting, physical pointer pauses for human takeover.
        s.state = SessionState::Acting;
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 105, y: 205 }),
            TakeoverAction::Pause
        );
        assert_eq!(s.state, SessionState::Paused);
    }

    #[test]
    fn physical_takeover_in_hands_free_mode_yields_and_auto_resumes_after_quiet_period() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        assert!(s.voice_active);
        s.state = SessionState::Acting;

        let t0 = Instant::now();
        assert_eq!(
            s.handle_hook_event_at(&TakeoverEvent::PhysicalPointer { x: 50, y: 60 }, t0),
            TakeoverAction::Pause
        );
        assert_eq!(s.state, SessionState::Paused);
        assert!(s.yield_resume_at.is_some());

        // Still paused before quiet period finishes.
        assert!(!s.poll_yield_resume(t0 + Duration::from_millis(900)));
        assert_eq!(s.state, SessionState::Paused);

        // Another user input pushes the quiet-period deadline forward.
        let t1 = t0 + Duration::from_millis(1_000);
        assert_eq!(
            s.handle_hook_event_at(&TakeoverEvent::PhysicalKey { key: "66".into() }, t1),
            TakeoverAction::None
        );
        assert!(!s.poll_yield_resume(t0 + Duration::from_millis(2_000)));
        assert_eq!(s.state, SessionState::Paused);

        // Once quiet period elapses after last user input, Listening resumes automatically.
        assert!(s.poll_yield_resume(t1 + Duration::from_millis(TAKEOVER_YIELD_RESUME_MS)));
        assert_eq!(s.state, SessionState::Listening);
        assert!(!s.takeover.paused());
        assert!(s.yield_resume_at.is_none());
    }

    #[test]
    fn explicit_pause_does_not_auto_resume() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        s.pause();
        assert_eq!(s.state, SessionState::Paused);
        assert!(!s.voice_active);
        assert!(s.yield_resume_at.is_none());
        assert!(!s.poll_yield_resume(Instant::now() + Duration::from_secs(60)));
        assert_eq!(s.state, SessionState::Paused);
    }

    #[test]
    fn finish_turn_and_cancel_confirm_return_to_listening_when_voice_active() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        s.state = SessionState::Idle;
        s.finish_turn();
        assert_eq!(s.state, SessionState::Listening);

        s.state = SessionState::Confirming;
        s.gate.pending_confirm = Some("press alt+f4".into());
        s.cancel_confirm();
        assert_eq!(s.state, SessionState::Listening);
        assert!(s.gate.pending_confirm.is_none());

        // Without voice_active, cancel_confirm returns to Idle.
        let mut s2 = Session::new(ExecutionMode::Drive);
        s2.state = SessionState::Confirming;
        s2.cancel_confirm();
        assert_eq!(s2.state, SessionState::Idle);
    }

    #[test]
    fn resume_restores_listening_after_stop() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        s.stop();
        assert_eq!(s.state, SessionState::Stopped);
        assert!(s.cancel.is_requested());
        s.resume();
        assert_eq!(s.state, SessionState::Listening);
        assert!(s.voice_active);
        assert!(!s.cancel.is_requested());
    }

    #[test]
    fn think_does_not_leave_confirming() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.state = SessionState::Confirming;
        s.think();
        assert_eq!(s.state, SessionState::Confirming);
    }

    #[test]
    fn resume_and_listen_clear_paused_takeover_state() {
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
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::Escape),
            TakeoverAction::None
        );
        assert_eq!(s.state, SessionState::Listening);
        assert_eq!(
            s.handle_hook_event(&TakeoverEvent::Escape),
            TakeoverAction::HardStop
        );
        assert_eq!(s.state, SessionState::Stopped);
        assert!(!s.voice_active);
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

    #[test]
    fn barge_in_pauses_active_action_but_keeps_thinking_listening() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.state = SessionState::Acting;
        s.barge_in();
        assert_eq!(s.state, SessionState::Paused);
        assert!(s.takeover.paused());

        let mut s2 = Session::new(ExecutionMode::Drive);
        s2.think();
        s2.barge_in();
        assert_eq!(s2.state, SessionState::Listening);
    }

    #[test]
    fn steer_during_confirm_does_not_clear_pending_card() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.state = SessionState::Confirming;
        s.gate.pending_confirm = Some("press enter".into());
        s.pending_command = Some(saiva_protocol::Command::Press {
            keys: vec!["enter".into()],
        });
        let accept = s.offer_steer("never mind, click cancel", crate::steer::SteerSource::Voice);
        assert_eq!(accept, crate::steer::SteerAccept::HeldForConfirm);
        assert_eq!(s.state, SessionState::Confirming);
        assert_eq!(s.gate.pending_confirm.as_deref(), Some("press enter"));
        assert!(s.pending_command.is_some());
        s.barge_in();
        assert_eq!(s.state, SessionState::Confirming);
        assert!(s.gate.pending_confirm.is_some());
    }

    #[test]
    fn takeover_snapshots_goal_for_later_resume() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        s.task_goal = Some("open notepad and type hello".into());
        s.last_command = Some("open \"notepad\"".into());
        s.state = SessionState::Acting;
        s.handle_hook_event(&TakeoverEvent::PhysicalPointer { x: 9, y: 9 });
        assert_eq!(s.state, SessionState::Paused);
        let snap = s.task_snapshot.as_ref().expect("snapshot");
        assert!(snap.goal.contains("notepad"));
        let prompt = s.take_resume_prompt().unwrap();
        assert!(prompt.contains("open notepad"));
        assert!(prompt.contains("do not treat Resume as Confirm approval"));
    }

    #[test]
    fn cancel_confirm_and_finish_turn_clear_held_aside_steers() {
        let mut s = Session::new(ExecutionMode::Drive);
        s.listen();
        s.state = SessionState::Confirming;
        s.gate.pending_confirm = Some("press enter".into());
        let accept = s.offer_steer("never mind, open chrome", crate::steer::SteerSource::Voice);
        assert_eq!(accept, crate::steer::SteerAccept::HeldForConfirm);
        assert!(!s.steers.is_empty());
        s.cancel_confirm();
        assert!(s.steers.is_empty());
        assert_ne!(s.state, SessionState::Confirming);

        s.state = SessionState::Acting;
        let _ = s.offer_steer("also open notepad", crate::steer::SteerSource::Cli);
        assert!(!s.steers.is_empty());
        s.finish_turn();
        assert!(s.steers.is_empty());
    }
}
