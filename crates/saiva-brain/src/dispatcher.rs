use futures_util::StreamExt;
use saiva_core::{
    execute_command, format_steer_block, format_user_preferences_block, instant_command,
    is_cloud_provider, rest_keyframe_hint, session_reflex, AuditEntry, AuditEventType,
    AuditOutcome, CoreError, DesktopBackends, ExecOutcome, ExecReport, ExecutionMode, LiveTarget,
    PolicyDecisionKind, Session, SessionReflex, SessionState, SteerAccept, SteerSource, TurnMemory,
};
use saiva_protocol::{Command, Origin, ParseOutcome, StreamingLineParser};

use crate::error::BrainError;
use crate::provider::BrainStream;
use crate::router::{local_decide_addressed, RoutePlan};

/// Maximum observe -> act -> re-observe iterations per user request.
pub const MAX_STEPS: usize = 12;
/// Time for the UI to settle after actions before the next observation.
const SETTLE_MS: u64 = 350;
/// Maximum UI actions executed from one planner response before re-observing.
pub const MAX_BATCH_ACTIONS: usize = 8;
/// Pause after a focus-changing action before the next action in the same batch.
const BATCH_SETTLE_MS: u64 = 150;

#[derive(Debug, Default)]
pub struct TurnLog {
    pub reports: Vec<ExecReport>,
    pub rejected: Vec<String>,
    pub skipped_llm: bool,
    /// Action failures and rejected planner lines seen during this turn.
    pub failures: Vec<String>,
    /// Session-memory context from earlier turns that was given to the planner.
    pub memory_context: String,
}

/// What one planner step produced.
#[derive(Debug, Default)]
struct StepResult {
    acted: bool,
    waited: bool,
    spoken: bool,
    done: bool,
    interrupted: bool,
    waiting_confirm: bool,
    failed: bool,
    commands: usize,
    failures: Vec<String>,
    rejected: Vec<String>,
    clicks: Vec<(i32, i32)>,
    /// UI actions attempted from this response.
    ui_actions: usize,
    /// Why the rest of the batch was abandoned, and at which action.
    halted: Option<(usize, String)>,
    skipped: usize,
    /// The last action may have moved focus, so settle and re-bind state.
    rebind: bool,
}

/// Unambiguous local reflexes (`stop`, `pause`, `resume`, `confirm`,
/// `cancel`, `copy`, `paste`, `undo`, `redo`, `press enter`,
/// `press escape`) run without the LLM. Every other natural-language request
/// runs a multi-step observe -> act -> re-observe loop: each step sends a fresh
/// screenshot plus accessibility labels (with #id and screen coordinates) and
/// the recent session history to the planner, executes the returned commands,
/// feeds any action failure back to the planner, and re-observes unless the
/// planner said done or performed no UI actions.
pub async fn run_turn(
    plan: &RoutePlan,
    session: &mut Session,
    backends: &mut DesktopBackends,
    user_text: &str,
    stream: Option<BrainStream>,
) -> Result<TurnLog, BrainError> {
    let mut log = TurnLog::default();
    if !local_decide_addressed(user_text) {
        return Ok(log);
    }
    if session.state == SessionState::Confirming {
        if let Some(reflex) = session_reflex(user_text) {
            if matches!(
                reflex,
                SessionReflex::Stop
                    | SessionReflex::Pause
                    | SessionReflex::Confirm
                    | SessionReflex::Cancel
            ) {
                log.skipped_llm = true;
                let note = apply_session_reflex(session, reflex);
                log.reports.push(ExecReport {
                    outcome: ExecOutcome::Spoken,
                    detail: note,
                });
                return Ok(log);
            }
        }
        // A steer must not clear, reuse, or approve the pending Confirm card.
        let _ = session.offer_steer(user_text, SteerSource::Voice);
        log.reports.push(ExecReport {
            outcome: ExecOutcome::WaitingConfirm,
            detail: "waiting for local Confirm".into(),
        });
        return Ok(log);
    }
    // Steer only when a planner/executor turn is actually running. VoiceGate
    // sets Thinking as soon as an utterance ends, before this function starts.
    if session.turn_in_flight {
        match session.offer_steer(user_text, SteerSource::Cli) {
            SteerAccept::Queued | SteerAccept::HeldForConfirm => {
                log.skipped_llm = true;
                log.reports.push(ExecReport {
                    outcome: ExecOutcome::Spoken,
                    detail: "queued mid-task steer".into(),
                });
                return Ok(log);
            }
            _ => {}
        }
    }
    session.turn_in_flight = true;
    session.task_goal = Some(user_text.to_string());
    session.live_screen.resume();
    session.observation = None;
    let (active_app, fg_title) = backends.accessibility.foreground_window();
    let active_window = fg_title.or_else(|| foreground_window_title(backends));
    let policy_eval = session
        .policy
        .evaluate(active_app.as_deref(), active_window.as_deref());
    let safe_active_window = if policy_eval.decision.is_sensitive() {
        None
    } else {
        active_window.clone()
    };

    if let Some(reflex) = session_reflex(user_text) {
        log.skipped_llm = true;
        let note = apply_session_reflex(session, reflex);
        log.reports.push(ExecReport {
            outcome: ExecOutcome::Spoken,
            detail: note.clone(),
        });
        let _ = session.audit.record(AuditEntry::sanitized(
            AuditEventType::Turn,
            active_app,
            active_window,
            session.speaker_audit_label(),
            Some(user_text),
            None,
            policy_eval.decision,
            AuditOutcome::Ok,
            Some(&note),
        ));
        record_turn_memory(session, user_text, safe_active_window, &log, Some(note));
        session.turn_in_flight = false;
        return Ok(log);
    }

    if policy_eval.decision == PolicyDecisionKind::Block {
        log.skipped_llm = true;
        let rule_pat = policy_eval
            .matched_rule
            .as_ref()
            .map(|r| r.pattern.as_str())
            .unwrap_or("policy");
        let reason = format!("blocked by app policy ({rule_pat})");
        log.reports.push(ExecReport {
            outcome: ExecOutcome::Denied,
            detail: reason.clone(),
        });
        let _ = session.audit.record(AuditEntry::sanitized(
            AuditEventType::PolicyBlock,
            active_app,
            active_window,
            session.speaker_audit_label(),
            Some(user_text),
            None,
            policy_eval.decision,
            AuditOutcome::Denied,
            Some(&reason),
        ));
        record_turn_memory(session, user_text, None, &log, Some(reason));
        session.turn_in_flight = false;
        return Ok(log);
    }

    if let Some(cmd) = instant_command(user_text) {
        log.skipped_llm = true;
        session.think();
        let mut note = None;
        let mut outcome_kind = AuditOutcome::Ok;
        match execute_command(session, backends, &cmd, Origin::LocalUser) {
            Ok(report) => {
                if report.outcome == ExecOutcome::Denied {
                    outcome_kind = AuditOutcome::Denied;
                }
                log.reports.push(report);
            }
            Err(CoreError::Stopped | CoreError::Paused) => {
                outcome_kind = AuditOutcome::Cancelled;
            }
            Err(err) => {
                outcome_kind = AuditOutcome::Error;
                note = Some(format!("failed: {err}"));
                log.failures.push(format!("failed: {err}"));
            }
        }
        let _ = session.audit.record(AuditEntry::sanitized(
            AuditEventType::Turn,
            active_app,
            active_window,
            session.speaker_audit_label(),
            Some(user_text),
            None,
            policy_eval.decision,
            outcome_kind,
            note.as_deref(),
        ));
        record_turn_memory(
            session,
            user_text,
            safe_active_window.clone(),
            &log,
            note.clone(),
        );
        spawn_memlayer_save(
            plan,
            session,
            user_text,
            safe_active_window,
            &log,
            note.as_deref(),
        );
        session.turn_in_flight = false;
        return Ok(log);
    }

    session.think();
    let long_term = match &plan.memlayer {
        Some(client) => {
            client
                .retrieve_context(&session.session_id, user_text)
                .await
        }
        None => None,
    };
    let short_term = session.format_memory_context();
    let memory_context = combine_memory_contexts(long_term.as_deref(), &short_term);
    log.memory_context = memory_context.clone();

    // A caller-supplied stream (tests, replays) is a single planner response.
    let outcome: Result<Option<String>, BrainError> = if let Some(stream) = stream {
        run_planner_stream(session, backends, stream, &mut log)
            .await
            .map(|_| None)
    } else {
        let cua_state = std::sync::Arc::new(tokio::sync::Mutex::new(
            crate::provider::CuaTurnState::default(),
        ));
        run_observed_loop(
            &plan.brain.spec,
            session,
            backends,
            user_text,
            &memory_context,
            &mut log,
            move |prompt, hint, jpeg| {
                let binding = plan.brain.clone();
                let cua_state = std::sync::Arc::clone(&cua_state);
                async move {
                    let mut guard = cua_state.lock().await;
                    crate::provider::stream_brain_observed_with_cua_state(
                        &binding, &prompt, &hint, jpeg, &mut guard,
                    )
                    .await
                }
            },
        )
        .await
    };

    // A pending confirm keeps its observation so the approved action is preflighted.
    if session.state != SessionState::Confirming {
        session.observation = None;
    } else {
        session.resume_goal_after_confirm = session.task_goal.is_some();
    }

    let note = match &outcome {
        Ok(Some(exit_reason)) => Some(exit_reason.clone()),
        Ok(None) if session.state == SessionState::Confirming => {
            Some("waiting for local Confirm".into())
        }
        Ok(_) => None,
        Err(err) => Some(format!("turn error: {err}")),
    };
    let turn_outcome = match &outcome {
        Ok(exit_reason) => {
            if exit_reason
                .as_deref()
                .is_some_and(|r| r.contains("waiting for local Confirm"))
                || session.state == SessionState::Confirming
            {
                AuditOutcome::Ok
            } else if exit_reason.as_deref().is_some_and(|r| {
                r.contains("Paused")
                    || r.contains("Stopped")
                    || r.contains("interrupted")
                    || r.contains("cancelled")
            }) {
                AuditOutcome::Cancelled
            } else if log.reports.iter().any(|r| r.outcome == ExecOutcome::Denied) {
                AuditOutcome::Denied
            } else {
                AuditOutcome::Ok
            }
        }
        Err(_) => AuditOutcome::Error,
    };
    let _ = session.audit.record(AuditEntry::sanitized(
        AuditEventType::Turn,
        active_app,
        active_window,
        session.speaker_audit_label(),
        Some(user_text),
        None,
        policy_eval.decision,
        turn_outcome,
        note.as_deref(),
    ));
    if session.state != SessionState::Confirming {
        record_turn_memory(
            session,
            user_text,
            safe_active_window.clone(),
            &log,
            note.clone(),
        );
    }
    spawn_memlayer_save(
        plan,
        session,
        user_text,
        safe_active_window,
        &log,
        note.as_deref(),
    );
    session.turn_in_flight = false;
    outcome?;
    Ok(log)
}

/// Apply a session-control reflex locally. Voice "confirm" never approves a
/// risky action: only a physical Confirm click on the HUD can do that.
fn apply_session_reflex(session: &mut Session, reflex: SessionReflex) -> String {
    match reflex {
        SessionReflex::Stop => {
            session.stop();
            "Stopped.".into()
        }
        SessionReflex::Pause => {
            session.pause();
            let _ = session.audit.record(AuditEntry::sanitized(
                AuditEventType::Turn,
                None,
                None,
                session.speaker_audit_label(),
                None,
                None,
                PolicyDecisionKind::Allow,
                AuditOutcome::Ok,
                Some("pause trigger=voice"),
            ));
            "Paused.".into()
        }
        SessionReflex::Resume => {
            session.resume();
            session.listen();
            let _ = session.audit.record(AuditEntry::sanitized(
                AuditEventType::Turn,
                None,
                None,
                session.speaker_audit_label(),
                None,
                None,
                PolicyDecisionKind::Allow,
                AuditOutcome::Ok,
                Some("resume trigger=voice"),
            ));
            "Resumed listening.".into()
        }
        SessionReflex::Confirm => {
            if session.state == SessionState::Confirming {
                "Waiting for a physical Confirm click on the SaiVa pill.".into()
            } else {
                "Nothing is waiting for confirmation.".into()
            }
        }
        SessionReflex::Cancel => {
            if session.state == SessionState::Confirming || session.gate.pending_confirm.is_some() {
                session.cancel_confirm();
                let _ = session.audit.record(AuditEntry::sanitized(
                    AuditEventType::Confirm,
                    None,
                    None,
                    session.speaker_audit_label(),
                    None,
                    None,
                    PolicyDecisionKind::Allow,
                    AuditOutcome::Cancelled,
                    Some("confirm cancelled trigger=voice"),
                ));
                "Cancelled the pending action.".into()
            } else {
                "Nothing to cancel.".into()
            }
        }
    }
}

fn foreground_window_title(backends: &mut DesktopBackends) -> Option<String> {
    let nodes = backends.accessibility.refresh().ok()?;
    nodes
        .iter()
        .find(|n| !n.is_password && !n.name.trim().is_empty())
        .map(|n| n.name.trim().chars().take(80).collect())
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect::<String>() + "..."
    }
}

fn combine_memory_contexts(long_term: Option<&str>, short_term: &str) -> String {
    let mut sections = Vec::new();
    if let Some(lt) = long_term.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("Long-term user memory (memlayer):\n{lt}"));
    }
    let st = short_term.trim();
    if !st.is_empty() {
        sections.push(st.to_string());
    }
    sections.join("\n\n")
}

fn spawn_memlayer_save(
    plan: &RoutePlan,
    session: &Session,
    user_text: &str,
    active_window: Option<String>,
    log: &TurnLog,
    note_override: Option<&str>,
) {
    let Some(client) = &plan.memlayer else {
        return;
    };
    let tool_events: Vec<serde_json::Value> = log
        .reports
        .iter()
        .map(|r| {
            serde_json::json!({
                "outcome": format!("{:?}", r.outcome),
                "detail": r.detail,
            })
        })
        .collect();
    let agent_output = note_override
        .map(str::to_string)
        .or_else(|| log.reports.last().map(|r| r.detail.clone()))
        .unwrap_or_else(|| "ok".into());
    let app = active_window.clone();
    let event = crate::memlayer::MemlayerTurnEvent::new(
        session.session_id.clone(),
        user_text.trim(),
        agent_output,
        tool_events,
        active_window,
        app,
    );
    client.spawn_save_event(event);
}

/// Append a compact summary of the finished turn to rolling session memory.
fn record_turn_memory(
    session: &mut Session,
    user_text: &str,
    active_window: Option<String>,
    log: &TurnLog,
    note_override: Option<String>,
) {
    let mut actions: Vec<String> = Vec::new();
    let mut says: Vec<String> = Vec::new();
    let mut done: Option<String> = None;
    for report in &log.reports {
        match report.outcome {
            ExecOutcome::Spoken => {
                says.push(report.detail.clone());
                actions.push(format!("spoken reply: {}", clip(&report.detail, 120)));
            }
            ExecOutcome::Done => done = Some(report.detail.clone()),
            ExecOutcome::Guided => {}
            ExecOutcome::WaitingConfirm => {
                actions.push(format!("waiting for confirm: {}", report.detail))
            }
            ExecOutcome::Denied => actions.push(format!("denied: {}", report.detail)),
            ExecOutcome::Planned => actions.push(format!("planned {}", report.detail)),
            ExecOutcome::Executed => actions.push(format!("ok {}", report.detail)),
        }
    }
    for failure in &log.failures {
        actions.push(clip(failure, 160));
    }
    let actions = actions.into_iter().map(|a| clip(&a, 160)).take(8).collect();
    let note = note_override.or_else(|| {
        let mut parts = Vec::new();
        if !says.is_empty() {
            parts.push(format!("said {:?}", says.join(" ")));
        }
        if let Some(d) = done {
            parts.push(format!("done {d:?}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(clip(&parts.join("; "), 240))
        }
    });
    let turn = TurnMemory {
        user_text: clip(user_text.trim(), 200),
        active_window,
        actions,
        note,
    };
    session.record_turn(saiva_core::redact_turn(&turn));
    persist_turn_if_enabled(session, &turn);
}

fn persist_turn_if_enabled(session: &Session, turn: &TurnMemory) {
    if !session.memory_enabled {
        return;
    }
    let runtime = std::env::var("SAIVA_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("saiva-memory"));
    let path = saiva_core::memory_path(&runtime);
    let mut file = saiva_core::load_memory(&path);
    saiva_core::push_turn(&mut file, turn.clone(), saiva_core::DEFAULT_MEMORY_TURNS);
    let _ = saiva_core::save_memory_atomic(&path, &file);
}

/// Poll local Stop / Escape / hotkey / takeover hooks while an in-flight model
/// request is awaiting a response, cancelling the request as soon as the user
/// pauses or stops SaiVa. Also drains captured mic PCM so audio recorded while
/// Thinking never queues up to run after the turn completes. Runs on the same
/// task as the turn, so the single desktop owner stays exclusive.
async fn await_planner_cancellable<Fut>(
    session: &mut Session,
    backends: &mut DesktopBackends,
    fut: Fut,
) -> Result<Option<BrainStream>, BrainError>
where
    Fut: std::future::Future<Output = Result<BrainStream, BrainError>>,
{
    tokio::pin!(fut);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(25));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            res = &mut fut => return res.map(Some),
            _ = tick.tick() => {
                let _ = backends.audio.poll_capture_16k();
                if poll_interrupt(session, backends, false) {
                    let _ = backends.hud.show_pill(session.hud_pill());
                    return Ok(None);
                }
            }
        }
    }
}

/// Apply pending Stop / Escape / hotkey / takeover input. Returns true when the
/// session is now paused or stopped. `mid_turn` is set between batched actions,
/// where the session is Idle although a turn is still running.
fn poll_interrupt(session: &mut Session, backends: &mut DesktopBackends, mid_turn: bool) -> bool {
    for event in backends.hooks.poll() {
        match session.handle_hook_event(&event) {
            saiva_core::TakeoverAction::Pause => {
                let _ = backends.input.release_held();
            }
            saiva_core::TakeoverAction::HardStop => {
                let _ = backends.input.release_held();
                let _ = backends.hud.clear_guide();
                let _ = backends.hud.clear_target_cue();
                let _ = backends.audio.interrupt_playback();
                let _ = backends.speech.interrupt();
            }
            saiva_core::TakeoverAction::None => {}
        }
    }
    if backends.hud.poll_stop() {
        session.pause();
        let _ = backends.input.release_held();
        let _ = backends.hud.clear_guide();
        let _ = backends.hud.clear_target_cue();
        let _ = backends.audio.interrupt_playback();
        let _ = backends.speech.interrupt();
    } else if backends.hud.poll_toggle() || backends.hooks.poll_hotkey() {
        // Outside a turn, leave paused/idle/stopped state alone.
        let inactive = matches!(session.state, SessionState::Paused | SessionState::Stopped)
            || (!mid_turn && session.state == SessionState::Idle);
        if !inactive {
            session.pause();
            let _ = backends.audio.interrupt_playback();
            let _ = backends.speech.interrupt();
        }
    }
    matches!(session.state, SessionState::Stopped | SessionState::Paused)
}

async fn run_observed_loop<F, Fut>(
    brain_spec: &str,
    session: &mut Session,
    backends: &mut DesktopBackends,
    user_text: &str,
    memory_context: &str,
    log: &mut TurnLog,
    mut planner: F,
) -> Result<Option<String>, BrainError>
where
    F: FnMut(String, String, Option<Vec<u8>>) -> Fut,
    Fut: std::future::Future<Output = Result<BrainStream, BrainError>>,
{
    let mut history: Vec<String> = Vec::new();
    let mut tried_clicks: Vec<(i32, i32)> = Vec::new();
    let mut last_step_clicks: Vec<(i32, i32)> = Vec::new();
    let mut last_fingerprint: Option<u64> = None;
    let mut exit_reason: Option<String> = None;
    let cloud_brain = is_cloud_provider(brain_spec);
    for step in 1..=MAX_STEPS {
        if matches!(session.state, SessionState::Stopped | SessionState::Paused) {
            exit_reason = Some(format!(
                "loop exited early before step {step}: session {:?}",
                session.state
            ));
            break;
        }
        let step_started = std::time::Instant::now();
        // Always read the OS foreground window: it drives policy and is passed
        // to the planner as ground truth for which app is focused.
        let (step_app, step_title) = backends.accessibility.foreground_window();
        let step_eval = session
            .policy
            .evaluate(step_app.as_deref(), step_title.as_deref());
        if step_eval.decision == PolicyDecisionKind::Block {
            let rule_pat = step_eval
                .matched_rule
                .as_ref()
                .map(|r| r.pattern.as_str())
                .unwrap_or("policy");
            let reason = format!("blocked by app policy ({rule_pat})");
            log.reports.push(ExecReport {
                outcome: ExecOutcome::Denied,
                detail: reason.clone(),
            });
            let _ = session.audit.record(AuditEntry::sanitized(
                AuditEventType::PolicyBlock,
                step_app,
                step_title,
                session.speaker_audit_label(),
                Some(user_text),
                None,
                step_eval.decision,
                AuditOutcome::Denied,
                Some(&reason),
            ));
            break;
        }

        let mut observation =
            if step_eval.decision == PolicyDecisionKind::NoCloudVision && cloud_brain {
                let rule_pat = step_eval
                    .matched_rule
                    .as_ref()
                    .map(|r| r.pattern.as_str())
                    .unwrap_or("policy");
                let detail = format!("redacted screenshot and UIA for cloud brain ({rule_pat})");
                let _ = session.audit.record(AuditEntry::sanitized(
                    AuditEventType::PolicyRedact,
                    step_app.clone(),
                    step_title.clone(),
                    session.speaker_audit_label(),
                    Some(user_text),
                    None,
                    step_eval.decision,
                    AuditOutcome::Ok,
                    Some(&detail),
                ));
                Observation {
                    hint: String::new(),
                    jpeg: None,
                    window: backends.capture.window_observation(),
                    uia_ms: 0,
                    capture_ms: 0,
                }
            } else {
                observe_screen(
                    backends,
                    step_eval.decision.is_sensitive(),
                    crate::provider::is_cua_brain_spec(brain_spec)
                        && !saiva_core::som_explicitly_enabled(),
                )
            };
        session.observation = observation.window.take();
        let focused = session
            .focused_id
            .and_then(|id| backends.accessibility.node(id));
        session.planned_target = Some(LiveTarget::from_parts(
            step_app.clone(),
            step_title.clone(),
            focused,
        ));
        if let Some(jpeg) = observation.jpeg.as_deref() {
            let _ = session
                .live_screen
                .consider(jpeg, 0, 0, std::time::Instant::now());
        }
        let current_fp =
            observation_fingerprint(&observation, step_app.as_deref(), step_title.as_deref());
        if step > 1 && !last_step_clicks.is_empty() && last_fingerprint == Some(current_fp) {
            if let Some(&(cx, cy)) = last_step_clicks.last() {
                history.push(format!(
                    "Warning: Step {} click at ({cx},{cy}) did not change the screen — do NOT click ({cx},{cy}) again; pick the matching element from the accessibility list, adjust coordinates to the exact visible control, or use a keyboard shortcut.",
                    step - 1
                ));
            }
        }
        last_fingerprint = Some(current_fp);
        let fg_hint = foreground_app_hint(
            step_app.as_deref(),
            step_title.as_deref(),
            step_eval.decision.is_sensitive(),
        );
        if matches!(session.state, SessionState::Stopped | SessionState::Paused) {
            exit_reason = Some(format!(
                "loop exited early before step {step}: session {:?}",
                session.state
            ));
            break;
        }
        let steer_items = session.steers.peek_all();
        let prompt = step_prompt(
            user_text,
            step,
            &history,
            memory_context,
            &fg_hint,
            &session.custom_instructions,
            &steer_items,
            &rest_keyframe_hint(&session.live_screen),
        );
        // Drain steers that were shown to this step so they are not repeated.
        while session.steers.pop().is_some() {}
        let observe_ms = step_started.elapsed().as_millis();
        let (uia_ms, capture_ms) = (observation.uia_ms, observation.capture_ms);
        let jpeg_kb = observation.jpeg.as_ref().map_or(0, |j| j.len() / 1024);
        let hint_chars = observation.hint.chars().count();
        let before = log.reports.len();
        let model_started = std::time::Instant::now();
        let Some(stream) = await_planner_cancellable(
            session,
            backends,
            planner(prompt, observation.hint, observation.jpeg),
        )
        .await?
        else {
            exit_reason = Some(format!(
                "loop cancelled during step {step} model request: session {:?}",
                session.state
            ));
            break;
        };
        let model_wait_ms = model_started.elapsed().as_millis();
        let reply_started = std::time::Instant::now();
        let result = run_planner_stream(session, backends, stream, log).await?;
        // Counts and durations only, so a slow turn can be traced to its stage.
        let timing = format!(
            "timing step={step} observe_ms={observe_ms} uia_ms={uia_ms} capture_ms={capture_ms} model_wait_ms={model_wait_ms} reply_and_act_ms={} jpeg_kb={jpeg_kb} hint_chars={hint_chars}",
            reply_started.elapsed().as_millis()
        );
        tracing::info!("{timing}");
        let _ = session.audit.record(AuditEntry::sanitized(
            AuditEventType::Turn,
            None,
            None,
            session.speaker_audit_label(),
            None,
            None,
            step_eval.decision,
            AuditOutcome::Ok,
            Some(&timing),
        ));
        for report in &log.reports[before..] {
            history.push(format!("Step {step} executed: {}", report.detail));
        }
        for &(cx, cy) in &result.clicks {
            if tried_clicks
                .iter()
                .any(|&(px, py)| (px - cx).abs() <= 6 && (py - cy).abs() <= 6)
            {
                history.push(format!(
                    "Warning: click at ({cx},{cy}) repeats an earlier coordinate in this turn — do NOT click ({cx},{cy}) again; choose a different accessibility element or keyboard shortcut."
                ));
            }
            tried_clicks.push((cx, cy));
        }
        last_step_clicks = result.clicks.clone();
        for failure in &result.failures {
            let entry = format!("Step {step} failed: {failure}");
            history.push(entry.clone());
            log.failures.push(entry);
        }
        for rejected in &result.rejected {
            let entry = format!("Step {step} rejected planner line: {rejected}");
            history.push(entry.clone());
            log.failures.push(entry);
        }
        if result.waiting_confirm || session.state == SessionState::Confirming {
            session.resume_goal_after_confirm = session.task_goal.is_some();
            exit_reason = Some("waiting for local Confirm".into());
            break;
        }
        if result.interrupted {
            exit_reason = Some(format!(
                "loop exited early at step {step}: interrupted (state={:?})",
                session.state
            ));
            break;
        }
        // A failed command is fed back to the planner so it can recover even
        // if it also emitted done. Rejected prose lines only trigger another
        // step when the planner has not already finished with done.
        let recoverable = result.failed || (!result.rejected.is_empty() && !result.done);
        if !recoverable && (result.done || (!result.acted && !result.waited)) {
            if result.spoken && !result.done && !result.acted {
                exit_reason = Some("spoken reply".into());
            } else if !result.done && !result.acted && !result.waited {
                exit_reason = Some(format!("loop exited at step {step}: no action emitted"));
            }
            break;
        }
        // Dry-run never changes the screen, so further observation adds nothing.
        if session.mode == ExecutionMode::DryRun || step == MAX_STEPS {
            if step == MAX_STEPS && !result.done && session.mode != ExecutionMode::DryRun {
                exit_reason = Some(format!(
                    "loop exited: reached max steps ({MAX_STEPS}) without done"
                ));
            }
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(SETTLE_MS)).await;
    }
    Ok(exit_reason)
}

/// Describe the OS-reported foreground window for the planner. Sensitive
/// (blocked / no-cloud-vision) windows never expose their app or title.
pub fn foreground_app_hint(app: Option<&str>, title: Option<&str>, sensitive: bool) -> String {
    if sensitive {
        return "Foreground app (OS-reported): [hidden by privacy policy]. Rely on the screenshot and the user's words.".to_string();
    }
    let clean = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "unknown".to_string())
    };
    format!(
        "Foreground app (OS-reported ground truth for which application is focused): active_app=\"{}\"; window_title=\"{}\".",
        clean(app),
        clean(title)
    )
}

#[allow(clippy::too_many_arguments)]
fn step_prompt(
    user_text: &str,
    step: usize,
    history: &[String],
    memory_context: &str,
    foreground_hint: &str,
    custom_instructions: &str,
    steers: &[saiva_core::SteerItem],
    live_hint: &str,
) -> String {
    let mut prompt = String::new();
    let prefs = format_user_preferences_block(custom_instructions);
    if !prefs.is_empty() {
        prompt.push_str(&prefs);
        prompt.push_str("\n\n");
    }
    if !memory_context.trim().is_empty() {
        prompt.push_str(memory_context.trim());
        prompt.push_str("\n\n");
    }
    if !foreground_hint.trim().is_empty() {
        prompt.push_str(foreground_hint.trim());
        prompt.push('\n');
    }
    if !live_hint.trim().is_empty() {
        prompt.push_str(live_hint.trim());
        prompt.push('\n');
    }
    let steer_block = format_steer_block(steers);
    if !steer_block.is_empty() {
        prompt.push_str(&steer_block);
        prompt.push('\n');
    }
    prompt.push_str("Current user request: ");
    prompt.push_str(user_text);
    if step > 1 || !history.is_empty() {
        prompt.push_str(&format!(
            "\n\nThis is observation step {step} of {MAX_STEPS} for the same request. Actions already taken:\n{}\nLook at the fresh screenshot and elements, continue the task, and emit done only when the entire request is complete. If an earlier step failed, recover with another approach (for example Ctrl+L in a browser to type a URL, or Ctrl+E in Microsoft Teams to search).",
            if history.is_empty() {
                "(none)".to_string()
            } else {
                history.join("\n")
            }
        ));
    }
    prompt
}

async fn run_planner_stream(
    session: &mut Session,
    backends: &mut DesktopBackends,
    mut stream: BrainStream,
    log: &mut TurnLog,
) -> Result<StepResult, BrainError> {
    let mut result = StepResult::default();
    let before = log.reports.len();
    let rejected_before = log.rejected.len();
    let mut parser = StreamingLineParser::new();
    let mut finished = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        for outcome in parser.push(&chunk) {
            if finished {
                continue;
            }
            if apply_outcome(session, backends, outcome, log, &mut result)? {
                finished = true;
            }
        }
    }
    if !finished {
        for outcome in parser.finish() {
            if finished {
                continue;
            }
            if apply_outcome(session, backends, outcome, log, &mut result)? {
                finished = true;
            }
        }
    }
    if let Some((index, reason)) = &result.halted {
        if result.skipped > 0 && !result.waiting_confirm {
            result.failures.push(format!(
                "batch halted at action {index} ({reason}); {} remaining command(s) not run",
                result.skipped
            ));
        }
    }
    result.commands = log.reports.len() - before;
    result.rejected = log.rejected[rejected_before..].to_vec();
    Ok(result)
}

struct Observation {
    hint: String,
    jpeg: Option<Vec<u8>>,
    window: Option<saiva_core::WindowObservation>,
    uia_ms: u128,
    capture_ms: u128,
}

/// Set SAIVA_DEBUG_FRAMES=1 (or true/yes/on) to dump the exact JPEG and UIA
/// label list sent to the VLM into `<runtime_dir>/debug/` on non-sensitive
/// windows. Disabled by default.
pub const ENV_DEBUG_FRAMES: &str = "SAIVA_DEBUG_FRAMES";

/// Maximum prioritized UIA elements included in both the Set-of-Mark overlay
/// and the planner prompt (strict 1:1 parity).
pub const MAX_PRIORITIZED_ELEMENTS: usize = saiva_core::MAX_RANKED_UIA_NODES;

pub fn debug_frames_enabled_from_value(val: Option<&str>) -> bool {
    val.map(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
    .unwrap_or(false)
}

fn debug_frames_enabled() -> bool {
    debug_frames_enabled_from_value(std::env::var(ENV_DEBUG_FRAMES).ok().as_deref())
}

fn dump_debug_frame(jpeg: &[u8], uia_hint: &str) {
    let base = std::env::var("SAIVA_RUNTIME_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("saiva-debug"));
    let dir = base.join("debug");
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join("last_vlm_frame.jpg"), jpeg);
        let _ = std::fs::write(dir.join("last_uia.txt"), uia_hint.as_bytes());
    }
}

fn observe_screen(
    backends: &mut DesktopBackends,
    sensitive: bool,
    prefer_clean_for_cua: bool,
) -> Observation {
    let uia_started = std::time::Instant::now();
    let nodes = backends.accessibility.refresh().unwrap_or_default();
    let uia_ms = uia_started.elapsed().as_millis();
    let prioritized = saiva_core::select_prioritized_nodes(&nodes, MAX_PRIORITIZED_ELEMENTS);
    let mut hint = format_selected_labels(&prioritized);
    if !sensitive {
        let visible_wins = backends.accessibility.visible_windows();
        if !visible_wins.is_empty() {
            let win_block = format!(
                "Visible windows (front-to-back, physical pixels):
{}",
                visible_wins.join(
                    "
"
                )
            );
            hint = if hint.is_empty() {
                win_block
            } else {
                format!(
                    "{win_block}
{hint}"
                )
            };
        }
    }
    let mut jpeg = None;
    let mut window = None;
    let use_som = !sensitive && !prefer_clean_for_cua && saiva_core::som_enabled();
    let som_boxes = if use_som {
        saiva_core::som_boxes_from_nodes(&prioritized)
    } else {
        Vec::new()
    };
    let capture_started = std::time::Instant::now();
    let frame_res = if use_som {
        backends.capture.capture_annotated(&som_boxes, true)
    } else {
        backends.capture.capture()
    };
    let capture_ms = capture_started.elapsed().as_millis();
    if let Ok(frame) = frame_res {
        window = frame.observation;
        let dims = if use_som && !frame.private_mode {
            format!(
                "Screen size: {}x{} pixels. Screenshot has numbered Set-of-Mark boxes [N] matching #N below (1:1 parity) plus 200px ruler ticks on top/left edges; prefer click #N when a numbered box matches your target.",
                frame.width, frame.height
            )
        } else {
            format!(
                "Screen size: {}x{} pixels. Coordinates below and in click/move commands are native physical screen pixels.",
                frame.width, frame.height
            )
        };
        hint = if hint.is_empty() {
            dims
        } else {
            format!("{dims}\n{hint}")
        };
        if !frame.private_mode && !frame.jpeg.is_empty() {
            if !sensitive && debug_frames_enabled() {
                dump_debug_frame(&frame.jpeg, &hint);
            }
            jpeg = Some(frame.jpeg);
        }
    }
    Observation {
        hint,
        jpeg,
        window,
        uia_ms,
        capture_ms,
    }
}

/// Format an already-prioritized node list (1:1 parity with Set-of-Mark boxes).
/// Unnamed text inputs (`Edit` / `ComboBox` / `Document`) are formatted as
/// `#id (Role) @ (cx,cy)` so compose fields without accessible names remain targetable.
pub fn format_selected_labels(nodes: &[saiva_core::AccessibilityNode]) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let (bx, by, bw, bh) = node.bounds;
        if bw <= 0 || bh <= 0 {
            continue;
        }
        let (cx, cy) = (bx + bw / 2, by + bh / 2);
        let role = node.role.trim();
        let raw_name = node.name.trim();
        let entry = if raw_name.is_empty() {
            if role.is_empty() {
                format!("#{} @ ({cx},{cy})", node.id)
            } else {
                format!("#{} ({}) @ ({cx},{cy})", node.id, role)
            }
        } else {
            let name = clip(raw_name, 80);
            if role.is_empty() {
                format!("#{} {} @ ({cx},{cy})", node.id, name)
            } else {
                format!("#{} {} ({}) @ ({cx},{cy})", node.id, name, role)
            }
        };
        lines.push(entry);
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!(
            "Visible accessibility elements on screen (#id name (role) @ (x,y) center):\n{}",
            lines.join("\n")
        )
    }
}

fn observation_fingerprint(obs: &Observation, app: Option<&str>, title: Option<&str>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    if let Some(a) = app {
        mix(&mut h, a.as_bytes());
    }
    mix(&mut h, b"|");
    if let Some(t) = title {
        mix(&mut h, t.as_bytes());
    }
    mix(&mut h, b"|");
    mix(&mut h, obs.hint.as_bytes());
    mix(&mut h, b"|");
    if let Some(jpeg) = &obs.jpeg {
        mix(&mut h, &(jpeg.len() as u64).to_le_bytes());
        // Sample evenly across the JPEG so even large frames hash in microseconds.
        let step = (jpeg.len() / 256).max(1);
        for &b in jpeg.iter().step_by(step) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

#[cfg(test)]
fn format_labels(nodes: &[saiva_core::AccessibilityNode]) -> String {
    let mut interactive: Vec<String> = Vec::new();
    let mut passive: Vec<String> = Vec::new();
    for node in nodes {
        if node.is_password {
            continue;
        }
        let raw_name = node.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let (bx, by, bw, bh) = node.bounds;
        if bw <= 0 || bh <= 0 {
            continue;
        }
        let name = clip(raw_name, 80);
        let (cx, cy) = (bx + bw / 2, by + bh / 2);
        let role = node.role.trim();
        let entry = if role.is_empty() {
            format!("#{} {} @ ({cx},{cy})", node.id, name)
        } else {
            format!("#{} {} ({}) @ ({cx},{cy})", node.id, name, role)
        };
        let bucket = if saiva_core::is_interactive_som_role(role) {
            &mut interactive
        } else {
            &mut passive
        };
        if !bucket.iter().any(|l| l == &entry) {
            bucket.push(entry);
        }
    }
    let mut labels = interactive;
    for item in passive {
        if labels.len() >= 120 {
            break;
        }
        if !labels.iter().any(|l| l == &item) {
            labels.push(item);
        }
    }
    labels.truncate(120);
    if labels.is_empty() {
        String::new()
    } else {
        format!(
            "Visible accessibility elements on screen (#id name (role) @ (x,y) center):\n{}",
            labels.join("\n")
        )
    }
}

fn is_ui_action(cmd: &Command) -> bool {
    !matches!(
        cmd,
        Command::Say { .. } | Command::Done { .. } | Command::Wait { .. } | Command::Guide(_)
    )
}

/// Apply one parsed line. Returns true when the planner emitted done.
/// Non-interrupt execution errors are recorded in the step result instead of
/// aborting the turn, so the observe-act loop can recover.
fn apply_outcome(
    session: &mut Session,
    backends: &mut DesktopBackends,
    outcome: ParseOutcome,
    log: &mut TurnLog,
    result: &mut StepResult,
) -> Result<bool, BrainError> {
    match outcome {
        ParseOutcome::Ignored => Ok(false),
        ParseOutcome::Rejected { line, error } => {
            log.rejected.push(format!("{line}: {error}"));
            // Later actions may depend on the one that could not be parsed.
            result
                .halted
                .get_or_insert_with(|| (result.ui_actions + 1, "unparseable command".into()));
            Ok(false)
        }
        ParseOutcome::Command(cmd) => {
            let action = is_ui_action(&cmd);
            let is_wait = matches!(cmd, Command::Wait { .. });
            let is_done = matches!(cmd, Command::Done { .. });
            if result.halted.is_some() {
                result.skipped += 1;
                if !result.waiting_confirm {
                    result.failed |= action;
                }
                return Ok(false);
            }
            if action {
                if result.ui_actions >= MAX_BATCH_ACTIONS {
                    result.halted = Some((
                        result.ui_actions + 1,
                        format!("batch limit of {MAX_BATCH_ACTIONS} actions"),
                    ));
                    result.skipped += 1;
                    result.failed = true;
                    return Ok(false);
                }
                result.ui_actions += 1;
                if result.ui_actions > 1 {
                    if result.rebind && session.mode != ExecutionMode::DryRun {
                        std::thread::sleep(std::time::Duration::from_millis(BATCH_SETTLE_MS));
                        if session.observation.is_some() {
                            session.observation = backends.capture.window_observation();
                        }
                        result.rebind = false;
                    }
                    if poll_interrupt(session, backends, true) {
                        result.interrupted = true;
                        result.halted = Some((result.ui_actions, format!("{:?}", session.state)));
                        result.skipped += 1;
                        return Ok(false);
                    }
                }
            }
            let index = result.ui_actions.max(1);
            match execute_command(session, backends, &cmd, Origin::Model) {
                Ok(report) => {
                    if report.outcome == ExecOutcome::Done {
                        result.done = true;
                    }
                    if action {
                        result.acted = true;
                    } else if is_wait {
                        result.waited = true;
                    } else if matches!(cmd, Command::Say { .. }) {
                        result.spoken = true;
                    }
                    match cmd {
                        Command::Click { x, y, .. } | Command::Double { x, y } => {
                            result.clicks.push((x, y));
                        }
                        Command::ClickElement { id, .. } => {
                            if let Some(node) = backends.accessibility.node(id) {
                                let (bx, by, bw, bh) = node.bounds;
                                if bw > 0 && bh > 0 {
                                    result.clicks.push((bx + bw / 2, by + bh / 2));
                                }
                            }
                        }
                        _ => {}
                    }
                    match report.outcome {
                        ExecOutcome::WaitingConfirm => {
                            result.waiting_confirm = true;
                            result.halted = Some((index, "waiting for local Confirm".into()));
                        }
                        ExecOutcome::Denied => {
                            result.failed = true;
                            result.halted = Some((index, format!("blocked: {}", report.detail)));
                        }
                        _ if report.detail.ends_with(saiva_core::READBACK_MISMATCH) => {
                            result.failed = true;
                            result.halted = Some((index, "typed text not confirmed".into()));
                        }
                        _ => {}
                    }
                    result.rebind |= matches!(
                        cmd,
                        Command::Click { .. }
                            | Command::Double { .. }
                            | Command::Drag { .. }
                            | Command::ClickElement { .. }
                            | Command::PressElement { .. }
                            | Command::FocusElement { .. }
                            | Command::Press { .. }
                            | Command::Open { .. }
                    );
                    log.reports.push(report);
                }
                Err(CoreError::Stopped | CoreError::Paused) => {
                    result.interrupted = true;
                    result.halted = Some((index, format!("{:?}", session.state)));
                    return Ok(false);
                }
                Err(err) => {
                    result.failed = true;
                    result.failures.push(format!("{} -> {err}", cmd.summary()));
                    result.halted = Some((index, err.to_string()));
                    return Ok(false);
                }
            }
            if is_done {
                result.done = true;
            }
            Ok(result.done && result.halted.is_none())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_core::AccessibilityNode;

    async fn run_batch(
        fake: saiva_core::FakeDesktop,
        session: &mut Session,
        lines: &str,
    ) -> (StepResult, TurnLog) {
        let mut backends = fake.into_backends();
        let mut log = TurnLog::default();
        let result = run_planner_stream(session, &mut backends, stream_of(lines), &mut log)
            .await
            .unwrap();
        (result, log)
    }

    fn observed_window() -> (saiva_core::WindowObservation, saiva_core::WindowProbe) {
        let obs = saiva_core::WindowObservation {
            hwnd: 1,
            bounds: (0, 0, 800, 600),
            covering: Vec::new(),
            screen: (1920, 1080),
        };
        let probe = saiva_core::WindowProbe {
            exists: true,
            visible: true,
            minimized: false,
            bounds: (0, 0, 800, 600),
            foreground: 1,
            window_at_point: Some(1),
            point_on_taskbar: false,
            screen: (1920, 1080),
        };
        (obs, probe)
    }

    #[tokio::test]
    async fn batch_runs_click_type_enter_in_order() {
        let fake = saiva_core::FakeDesktop::default();
        let input = fake.input.log.clone();
        let mut session = Session::new(ExecutionMode::Drive);
        let (result, log) = run_batch(
            fake,
            &mut session,
            "click 100 100\ntype \"hello\"\npress enter\ndone\n",
        )
        .await;
        assert!(result.waiting_confirm, "{result:?}");
        assert!(!result.interrupted, "{result:?}");
        assert_eq!(
            log.reports.last().map(|r| &r.outcome),
            Some(&ExecOutcome::WaitingConfirm)
        );
        let input = input.lock().unwrap().join("|");
        let at = |s: &str| {
            input
                .find(s)
                .unwrap_or_else(|| panic!("{s} missing: {input}"))
        };
        assert!(at("click 100 100") < at("type hello"));
        assert!(
            !input.contains("press enter"),
            "Enter must wait for Confirm: {input}"
        );
    }

    #[tokio::test]
    async fn batch_stops_on_first_failure_and_reports_the_index() {
        let fake = saiva_core::FakeDesktop::default();
        let input = fake.input.log.clone();
        let mut session = Session::new(ExecutionMode::Drive);
        let (result, _) = run_batch(
            fake,
            &mut session,
            "click 100 100\nclick #99\ntype \"hello\"\ndone\n",
        )
        .await;
        assert!(result.failed && !result.done);
        assert_eq!(result.halted.as_ref().map(|h| h.0), Some(2));
        assert!(
            result.failures.iter().any(|f| f.contains("2 remaining")),
            "{result:?}"
        );
        assert!(!input.lock().unwrap().join("|").contains("type hello"));
    }

    #[tokio::test]
    async fn batch_stops_on_needs_confirm() {
        let fake = saiva_core::FakeDesktop::default();
        let input = fake.input.log.clone();
        let mut session = Session::new(ExecutionMode::Drive);
        let (result, log) = run_batch(
            fake,
            &mut session,
            "press ctrl+w\ntype \"hello\"\npress enter\n",
        )
        .await;
        assert!(result.waiting_confirm, "{result:?}");
        assert!(!result.interrupted, "{result:?}");
        assert!(
            result.failures.is_empty(),
            "Confirm halt must not be recorded as a failure: {result:?}"
        );
        assert_eq!(log.reports[0].outcome, ExecOutcome::WaitingConfirm);
        assert_eq!(log.reports.len(), 1);
        assert!(input.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn batch_stops_on_destructive_element_click() {
        let fake = saiva_core::FakeDesktop::default();
        let input = fake.input.log.clone();
        let mut session = Session::new(ExecutionMode::Drive);
        let (result, log) = run_batch(
            fake,
            &mut session,
            "click #3\ntype \"hello\"\npress enter\n",
        )
        .await;
        assert!(result.waiting_confirm, "{result:?}");
        assert!(!result.interrupted, "{result:?}");
        assert_eq!(log.reports.len(), 1);
        assert_eq!(log.reports[0].outcome, ExecOutcome::WaitingConfirm);
        assert!(input.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn batch_halts_when_readback_does_not_show_the_text() {
        let mut fake = saiva_core::FakeDesktop::default();
        fake.accessibility.field_value = Some(saiva_core::FieldValue::Text("other".into()));
        let input = fake.input.log.clone();
        let mut session = Session::new(ExecutionMode::Drive);
        let (result, log) =
            run_batch(fake, &mut session, "type \"hello\"\npress enter\ndone\n").await;
        assert!(result.failed && !result.done);
        assert!(log.reports[0]
            .detail
            .ends_with(saiva_core::READBACK_MISMATCH));
        assert!(!input.lock().unwrap().join("|").contains("press"));
    }

    #[tokio::test]
    async fn preflight_blocks_typing_after_focus_moves() {
        let fake = saiva_core::FakeDesktop::default();
        let input = fake.input.log.clone();
        let (obs, mut probe) = observed_window();
        probe.foreground = 2;
        *fake.capture.window.lock().unwrap() = Some((obs.clone(), probe));
        let mut session = Session::new(ExecutionMode::Drive);
        session.observation = Some(obs);
        let (result, _) = run_batch(fake, &mut session, "type \"hello\"\npress enter\n").await;
        assert!(
            result.failures[0].contains("preflight_failed: focus_changed"),
            "{result:?}"
        );
        assert!(input.lock().unwrap().is_empty());
        assert_eq!(session.state, SessionState::Idle);
    }

    /// The observed window (a search popup, say) is gone and another has focus.
    fn closed_window_fake() -> (saiva_core::FakeDesktop, Session) {
        let fake = saiva_core::FakeDesktop::default();
        let (obs, mut probe) = observed_window();
        probe.exists = false;
        probe.visible = false;
        probe.foreground = 2;
        *fake.capture.window.lock().unwrap() = Some((obs.clone(), probe));
        let mut session = Session::new(ExecutionMode::Drive);
        session.observation = Some(obs);
        (fake, session)
    }

    #[tokio::test]
    async fn global_hotkeys_run_after_the_observed_window_closed() {
        for line in ["press win\n", "press win+s\n", "press alt+tab\n"] {
            let (fake, mut session) = closed_window_fake();
            let input = fake.input.log.clone();
            let (result, _) = run_batch(fake, &mut session, line).await;
            assert!(result.failures.is_empty(), "{line}: {result:?}");
            assert!(!input.lock().unwrap().is_empty(), "{line}");
        }
    }

    #[tokio::test]
    async fn taskbar_click_runs_after_the_observed_window_closed() {
        let (fake, mut session) = closed_window_fake();
        let input = fake.input.log.clone();
        let (result, _) = run_batch(fake, &mut session, "click 685 1050\n").await;
        assert!(result.failures.is_empty(), "{result:?}");
        assert!(input.lock().unwrap().join("|").contains("click 685 1050"));
    }

    #[tokio::test]
    async fn closed_window_still_blocks_inside_clicks_typing_and_window_keys() {
        for line in ["click 100 100\n", "type \"hello\"\n", "press tab\n"] {
            let (fake, mut session) = closed_window_fake();
            let input = fake.input.log.clone();
            let (result, _) = run_batch(fake, &mut session, line).await;
            assert!(
                result.failures[0].contains("preflight_failed"),
                "{line}: {result:?}"
            );
            assert!(input.lock().unwrap().is_empty(), "{line}");
        }
    }

    #[tokio::test]
    async fn batch_is_capped() {
        let fake = saiva_core::FakeDesktop::default();
        let mut session = Session::new(ExecutionMode::Drive);
        let lines = "press tab\n".repeat(MAX_BATCH_ACTIONS + 3);
        let (result, log) = run_batch(fake, &mut session, &lines).await;
        assert_eq!(log.reports.len(), MAX_BATCH_ACTIONS);
        assert_eq!(result.skipped, 3);
        assert!(result.failed);
    }

    #[test]
    fn labels_include_ids_roles_and_center_coordinates() {
        let nodes = vec![
            AccessibilityNode {
                id: 12,
                name: "Calendar".into(),
                role: "Button".into(),
                is_password: false,
                enabled: true,
                bounds: (10, 180, 28, 30),
            },
            AccessibilityNode {
                id: 13,
                name: "secret".into(),
                role: "Edit".into(),
                is_password: true,
                enabled: true,
                bounds: (0, 0, 10, 10),
            },
        ];
        let hint = format_labels(&nodes);
        assert!(hint.contains("#12 Calendar (Button) @ (24,195)"), "{hint}");
        assert!(!hint.contains("secret"));
    }

    fn stream_of(lines: &str) -> BrainStream {
        let owned = lines.to_string();
        Box::pin(futures_util::stream::iter(vec![Ok(owned)]))
    }

    #[tokio::test]
    async fn multistep_loop_reobserves_until_done() {
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let mut log = TurnLog::default();
        let mut calls: Vec<String> = Vec::new();
        let responses = [
            "click 100 100\n",
            "say \"You have 2 meetings today\"\ndone \"checked calendar\"\n",
        ];
        run_observed_loop(
            "fake:demo",
            &mut session,
            &mut backends,
            "go to calendar and check for the meeting which got scheduled for me today",
            "",
            &mut log,
            |prompt, _hint, _jpeg| {
                let idx = calls.len();
                calls.push(prompt);
                let body = responses[idx.min(responses.len() - 1)];
                async move { Ok(stream_of(body)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[1].contains("observation step 2"));
        assert!(calls[1].contains("Step 1 executed"));
        assert!(log.reports.iter().any(|r| r.detail.contains("2 meetings")));
        assert!(log.reports.iter().any(|r| r.outcome == ExecOutcome::Done));
    }

    #[tokio::test]
    async fn multistep_loop_stops_at_max_steps() {
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let mut log = TurnLog::default();
        let mut calls = 0usize;
        run_observed_loop(
            "fake:demo",
            &mut session,
            &mut backends,
            "keep going",
            "",
            &mut log,
            |_p, _h, _j| {
                calls += 1;
                async move { Ok(stream_of("scroll down\n")) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls, MAX_STEPS);
    }

    #[tokio::test]
    async fn failed_action_is_fed_back_and_loop_recovers() {
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let mut log = TurnLog::default();
        let mut calls: Vec<String> = Vec::new();
        let responses = [
            // Missing element fails; the trailing done must not end the turn.
            "press #999\ndone \"opened\"\n",
            "press ctrl+l\ntype \"outlook.com\"\npress enter\ndone \"opened outlook\"\n",
        ];
        run_observed_loop(
            "fake:demo",
            &mut session,
            &mut backends,
            "open website outlook.com",
            "",
            &mut log,
            |prompt, _hint, _jpeg| {
                let idx = calls.len();
                calls.push(prompt);
                let body = responses[idx.min(responses.len() - 1)];
                async move { Ok(stream_of(body)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(
            calls[1].contains("Step 1 failed: press #999"),
            "{}",
            calls[1]
        );
        assert!(calls[1].contains("recover"), "{}", calls[1]);
        assert!(log.failures.iter().any(|f| f.contains("Step 1 failed")));
        assert!(log.reports.iter().any(|r| r.detail.contains("ctrl+l")));
    }

    #[test]
    fn step_prompt_puts_foreground_app_ground_truth_first() {
        let hint = foreground_app_hint(Some("Grok Bot.exe"), Some("Grok Bot"), false);
        assert!(hint.contains("active_app=\"Grok Bot.exe\""), "{hint}");
        assert!(hint.contains("window_title=\"Grok Bot\""), "{hint}");
        let p = step_prompt("Open Microsoft Teams.", 1, &[], "", &hint, "", &[], "");
        assert!(
            p.starts_with("Foreground app (OS-reported ground truth"),
            "{p}"
        );
        assert!(
            p.contains("Current user request: Open Microsoft Teams."),
            "{p}"
        );
        let hidden = foreground_app_hint(Some("1Password.exe"), Some("Personal Vault"), true);
        assert!(!hidden.contains("1Password"), "{hidden}");
        assert!(!hidden.contains("Vault"), "{hidden}");
        assert!(foreground_app_hint(None, None, false).contains("active_app=\"unknown\""));
    }

    #[test]
    fn step_prompt_carries_history_and_session_memory() {
        let p = step_prompt(
            "go to calendar",
            2,
            &["Step 1 executed: press #12".into()],
            "",
            "",
            "",
            &[],
            "",
        );
        assert!(p.contains("observation step 2"));
        assert!(p.contains("Step 1 executed: press #12"));
        assert_eq!(
            step_prompt("hello", 1, &[], "", "", "", &[], ""),
            "Current user request: hello"
        );

        let memory = "Recent session history (oldest to newest):\n1. User: \"Open Microsoft Edge\" | Actions: planned open \"Microsoft Edge\"";
        let p2 = step_prompt("Open website outlook.com", 1, &[], memory, "", "", &[], "");
        assert!(p2.contains("Open Microsoft Edge"), "{p2}");
        assert!(
            p2.contains("Current user request: Open website outlook.com"),
            "{p2}"
        );
    }

    #[tokio::test]
    async fn second_turn_receives_first_turn_in_session_memory() {
        let plan = RoutePlan::from_config(
            &crate::config::AppConfig::parse("version = 1\n[routing]\nbrain = \"fake:demo\"\n")
                .unwrap(),
        )
        .unwrap();
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::DryRun);

        let first = run_turn(
            &plan,
            &mut session,
            &mut backends,
            "Open Microsoft Edge",
            None,
        )
        .await
        .unwrap();
        assert!(!first.skipped_llm);
        assert!(first.memory_context.is_empty());
        assert_eq!(session.memory.len(), 1);
        assert_eq!(session.memory[0].user_text, "Open Microsoft Edge");

        let second = run_turn(
            &plan,
            &mut session,
            &mut backends,
            "Open website outlook.com",
            None,
        )
        .await
        .unwrap();
        assert!(
            second.memory_context.contains("Open Microsoft Edge"),
            "{}",
            second.memory_context
        );
        assert_eq!(session.memory.len(), 2);
    }

    #[tokio::test]
    async fn session_reflexes_skip_the_llm_and_open_requests_do_not() {
        let plan = RoutePlan::from_config(
            &crate::config::AppConfig::parse("version = 1\n[routing]\nbrain = \"fake:demo\"\n")
                .unwrap(),
        )
        .unwrap();
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::DryRun);

        let copy = run_turn(&plan, &mut session, &mut backends, "Copy.", None)
            .await
            .unwrap();
        assert!(copy.skipped_llm);

        let pause = run_turn(&plan, &mut session, &mut backends, "pause", None)
            .await
            .unwrap();
        assert!(pause.skipped_llm);
        assert_eq!(session.state, SessionState::Paused);

        session.resume();
        let open = run_turn(&plan, &mut session, &mut backends, "open notepad", None)
            .await
            .unwrap();
        assert!(!open.skipped_llm);
    }

    #[tokio::test]
    async fn no_cloud_vision_strips_screenshot_and_uia_for_cloud_brain() {
        let mut fake = saiva_core::FakeDesktop::default();
        fake.accessibility.foreground_app = Some("chrome.exe".into());
        fake.accessibility.foreground_title = Some("HDFC NetBanking - Account Summary".into());
        let mut backends = fake.into_backends();

        let dir = tempfile::tempdir().unwrap();
        let audit_path = dir.path().join("audit.jsonl");
        let policy = saiva_core::AppPolicyEngine::new(true, None, Vec::new());
        let audit = saiva_core::AuditLogger::new(true, audit_path.clone());
        let mut session =
            saiva_core::Session::with_runtime_controls(ExecutionMode::Drive, policy, audit);
        let mut log = TurnLog::default();
        let mut seen_hint = None;
        let mut seen_jpeg = None;
        run_observed_loop(
            "openai:gpt-4.1",
            &mut session,
            &mut backends,
            "check my balance",
            "",
            &mut log,
            |_prompt, hint, jpeg| {
                seen_hint = Some(hint);
                seen_jpeg = Some(jpeg);
                async move {
                    Ok(stream_of(
                        "say \"I cannot see this banking window.\"\ndone \"ok\"\n",
                    ))
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(
            seen_hint.as_deref(),
            Some(""),
            "UIA hint must be stripped for cloud brain"
        );
        assert_eq!(
            seen_jpeg,
            Some(None),
            "JPEG screenshot must be stripped for cloud brain"
        );

        let entries = saiva_core::AuditLogger::tail(&audit_path, 10).unwrap();
        assert!(entries.iter().any(|e| {
            e.event_type == saiva_core::AuditEventType::PolicyRedact
                && e.policy_decision == saiva_core::PolicyDecisionKind::NoCloudVision
                && e.window_title.as_deref() == Some("[REDACTED]")
        }));
    }

    #[tokio::test]
    async fn no_cloud_vision_still_allows_local_brain_observation() {
        let mut fake = saiva_core::FakeDesktop::default();
        fake.accessibility.foreground_app = Some("chrome.exe".into());
        fake.accessibility.foreground_title = Some("HDFC NetBanking".into());
        let mut backends = fake.into_backends();

        let policy = saiva_core::AppPolicyEngine::new(true, None, Vec::new());
        let mut session = saiva_core::Session::with_runtime_controls(
            ExecutionMode::Drive,
            policy,
            saiva_core::AuditLogger::disabled(),
        );
        let mut log = TurnLog::default();
        let mut seen_jpeg = None;
        let mut seen_hint = String::new();
        run_observed_loop(
            "ollama:llama3.2",
            &mut session,
            &mut backends,
            "summarize page",
            "",
            &mut log,
            |_prompt, hint, jpeg| {
                seen_hint = hint;
                seen_jpeg = jpeg;
                async move { Ok(stream_of("done \"ok\"\n")) }
            },
        )
        .await
        .unwrap();

        assert!(seen_jpeg.is_some(), "local brain should receive screenshot");
        assert!(
            seen_hint.contains("OK"),
            "local brain should receive UIA labels"
        );
    }

    #[tokio::test]
    async fn block_policy_refuses_planner_and_input_driver() {
        let mut fake = saiva_core::FakeDesktop::default();
        fake.accessibility.foreground_app = Some("1Password.exe".into());
        fake.accessibility.foreground_title = Some("1Password - Personal Vault".into());
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();

        let dir = tempfile::tempdir().unwrap();
        let audit_path = dir.path().join("audit.jsonl");
        let policy = saiva_core::AppPolicyEngine::new(true, None, Vec::new());
        let audit = saiva_core::AuditLogger::new(true, audit_path.clone());
        let mut session =
            saiva_core::Session::with_runtime_controls(ExecutionMode::Drive, policy, audit);
        let plan = RoutePlan::from_config(&crate::AppConfig::default()).unwrap();
        let log = run_turn(&plan, &mut session, &mut backends, "copy", None)
            .await
            .unwrap();
        assert!(log.skipped_llm);
        assert!(log.reports.iter().any(|r| r.outcome == ExecOutcome::Denied));
        assert!(
            input_log.lock().unwrap().is_empty(),
            "InputDriver must never be called when app policy blocks"
        );

        let entries = saiva_core::AuditLogger::tail(&audit_path, 10).unwrap();
        assert!(entries.iter().any(|e| {
            e.event_type == saiva_core::AuditEventType::PolicyBlock
                && e.policy_decision == saiva_core::PolicyDecisionKind::Block
                && e.outcome == saiva_core::AuditOutcome::Denied
                && e.window_title.as_deref() == Some("[REDACTED]")
        }));
    }

    #[test]
    fn format_labels_prioritizes_interactive_controls_skips_zero_bounds_and_clips_long_names() {
        let long_chat = "Vani Korivi, 2 unread messages, Yesterday 5:30 PM, Hey please check the deployment status for today";
        let nodes = vec![
            saiva_core::AccessibilityNode {
                id: 1,
                name: "Microsoft Teams".into(),
                role: "Window".into(),
                is_password: false,
                enabled: true,
                bounds: (0, 0, 1920, 1080),
            },
            saiva_core::AccessibilityNode {
                id: 2,
                name: "Hidden".into(),
                role: "Button".into(),
                is_password: false,
                enabled: true,
                bounds: (10, 10, 0, 0),
            },
            saiva_core::AccessibilityNode {
                id: 3,
                name: "Unread".into(),
                role: "CheckBox".into(),
                is_password: false,
                enabled: true,
                bounds: (120, 160, 60, 28),
            },
            saiva_core::AccessibilityNode {
                id: 4,
                name: long_chat.into(),
                role: "ListItem".into(),
                is_password: false,
                enabled: true,
                bounds: (100, 220, 260, 56),
            },
        ];
        let hint = format_labels(&nodes);
        assert!(!hint.contains("Hidden"), "zero-size node should be omitted");
        assert!(hint.contains("#3 Unread (CheckBox) @ (150,174)"));
        assert!(
            hint.contains("#4 Vani Korivi"),
            "long chat item should be clipped, not dropped"
        );
        assert!(hint.contains("..."));
        let idx_unread = hint.find("#3 Unread").unwrap();
        let idx_window = hint.find("#1 Microsoft Teams").unwrap();
        assert!(
            idx_unread < idx_window,
            "interactive controls must appear before passive Window/Text nodes"
        );
    }

    #[tokio::test]
    async fn unchanged_screen_after_click_warns_planner_not_to_repeat_coordinate() {
        let mut session = Session::new(ExecutionMode::Drive);
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        let mut log = TurnLog::default();
        let mut prompts: Vec<String> = Vec::new();
        let mut call = 0usize;
        run_observed_loop(
            "openai:gpt-4.1",
            &mut session,
            &mut backends,
            "Select unread.",
            "",
            &mut log,
            |prompt, _hint, _jpeg| {
                prompts.push(prompt);
                call += 1;
                async move {
                    if call == 1 {
                        Ok(stream_of("click 263 177\n"))
                    } else {
                        Ok(stream_of("click 150 174\ndone\n"))
                    }
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(call, 2);
        assert!(
            prompts[1].contains("did not change the screen")
                && prompts[1].contains("do NOT click (263,177) again"),
            "step 2 prompt should warn about unchanged screen after click: {}",
            prompts[1]
        );
    }

    #[tokio::test]
    async fn rejected_prose_with_done_stops_instead_of_looping_six_times() {
        let mut session = Session::new(ExecutionMode::Drive);
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        let mut log = TurnLog::default();
        let mut calls = 0usize;
        run_observed_loop(
            "openai:gpt-4.1",
            &mut session,
            &mut backends,
            "Select unread.",
            "",
            &mut log,
            |_prompt, _hint, _jpeg| {
                calls += 1;
                async move { Ok(stream_of("I see no unread messages.\ndone\n")) }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls, 1,
            "should not loop 6x when planner emitted done alongside a rejected line"
        );
    }

    #[test]
    fn som_boxes_and_prompt_labels_have_strict_1to1_parity_with_unnamed_compose_fields() {
        let mut nodes = Vec::new();
        for i in 1..=85u32 {
            nodes.push(saiva_core::AccessibilityNode {
                id: i,
                name: format!("Browser Tab {i}"),
                role: "TabItem".into(),
                is_password: false,
                enabled: true,
                bounds: ((i as i32) * 14, 18, 120, 32),
            });
        }
        nodes.push(saiva_core::AccessibilityNode {
            id: 160,
            name: "To".into(),
            role: "Edit".into(),
            is_password: false,
            enabled: true,
            bounds: (650, 250, 500, 34),
        });
        nodes.push(saiva_core::AccessibilityNode {
            id: 161,
            name: "Add a subject".into(),
            role: "Edit".into(),
            is_password: false,
            enabled: true,
            bounds: (650, 310, 500, 34),
        });
        nodes.push(saiva_core::AccessibilityNode {
            id: 162,
            name: "".into(),
            role: "Document".into(),
            is_password: false,
            enabled: true,
            bounds: (650, 370, 700, 350),
        });
        nodes.push(saiva_core::AccessibilityNode {
            id: 163,
            name: "Send".into(),
            role: "Button".into(),
            is_password: false,
            enabled: true,
            bounds: (650, 190, 90, 36),
        });

        let prioritized = saiva_core::select_prioritized_nodes(&nodes, MAX_PRIORITIZED_ELEMENTS);
        let boxes = saiva_core::som_boxes_from_nodes(&prioritized);
        let hint = format_selected_labels(&prioritized);

        assert_eq!(boxes.len(), prioritized.len());
        for b in &boxes {
            let needle = format!("#{} ", b.id);
            assert!(
                hint.contains(&needle),
                "SoM box [{}] must exist in prompt labels: {hint}",
                b.id
            );
        }
        assert!(hint.contains("#160 To (Edit)"));
        assert!(hint.contains("#161 Add a subject (Edit)"));
        assert!(hint.contains("#162 (Document) @ (1000,545)"));
        assert!(hint.contains("#163 Send (Button)"));
        assert!(debug_frames_enabled_from_value(Some("1")));
        assert!(debug_frames_enabled_from_value(Some("true")));
        assert!(!debug_frames_enabled_from_value(Some("0")));
        assert!(!debug_frames_enabled_from_value(None));
    }

    #[tokio::test]
    async fn wait_without_done_continues_observe_loop_to_next_step() {
        let mut session = Session::new(ExecutionMode::Drive);
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        let mut log = TurnLog::default();
        let mut calls = 0usize;
        run_observed_loop(
            "openai-cua:gpt-5.4",
            &mut session,
            &mut backends,
            "Open Microsoft Edge",
            "",
            &mut log,
            |_prompt, _hint, _jpeg| {
                calls += 1;
                let resp = if calls == 1 {
                    "wait 50\n"
                } else {
                    "press win\ndone \"opened\"\n"
                };
                async move { Ok(stream_of(resp)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls, 2,
            "wait without done must continue to next observation step"
        );
    }

    #[tokio::test]
    async fn observed_loop_reports_paused_and_no_action_exit_reasons() {
        let mut session = Session::new(ExecutionMode::Drive);
        session.pause();
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        let mut log = TurnLog::default();
        let reason = run_observed_loop(
            "openai-cua:gpt-5.4",
            &mut session,
            &mut backends,
            "type hello",
            "",
            &mut log,
            |_p, _h, _j| async { Ok(stream_of("done \"ok\"\n")) },
        )
        .await
        .unwrap();
        assert!(
            reason.as_deref().unwrap_or("").contains("Paused"),
            "expected Paused exit reason, got {reason:?}"
        );

        let mut session2 = Session::new(ExecutionMode::Drive);
        let mut backends2 = saiva_core::FakeDesktop::default().into_backends();
        let mut log2 = TurnLog::default();
        let reason2 = run_observed_loop(
            "openai-cua:gpt-5.4",
            &mut session2,
            &mut backends2,
            "type hello",
            "",
            &mut log2,
            |_p, _h, _j| async { Ok(stream_of("say \"thinking\"\n")) },
        )
        .await
        .unwrap();
        assert!(
            reason2.as_deref().unwrap_or("").contains("spoken reply"),
            "expected spoken-reply exit reason, got {reason2:?}"
        );
    }

    #[tokio::test]
    async fn in_flight_planner_cancels_promptly_on_hotkey_pause() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        struct DelayedHotkeyHooks {
            trigger: Arc<AtomicBool>,
        }
        impl saiva_core::TakeoverHooks for DelayedHotkeyHooks {
            fn poll(&mut self) -> Vec<saiva_core::TakeoverEvent> {
                Vec::new()
            }
            fn poll_hotkey(&mut self) -> bool {
                self.trigger.swap(false, Ordering::SeqCst)
            }
        }

        let trigger = Arc::new(AtomicBool::new(false));
        let trigger_bg = Arc::clone(&trigger);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            trigger_bg.store(true, Ordering::SeqCst);
        });

        let mut session = Session::new(ExecutionMode::Drive);
        session.think();
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        backends.hooks = Box::new(DelayedHotkeyHooks { trigger });
        let mut log = TurnLog::default();

        let started = std::time::Instant::now();
        let reason = run_observed_loop(
            "openai-cua:gpt-5.4",
            &mut session,
            &mut backends,
            "slow request",
            "",
            &mut log,
            |_p, _h, _j| async {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                Ok(stream_of("done \"too late\"\n"))
            },
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "expected prompt cancellation, took {elapsed:?}"
        );
        assert_eq!(session.state, SessionState::Paused);
        assert!(
            reason.as_deref().unwrap_or("").contains("cancelled"),
            "expected cancelled exit reason, got {reason:?}"
        );
    }

    #[tokio::test]
    async fn confirm_halt_is_pending_not_failed_or_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let audit_path = dir.path().join("audit.jsonl");
        let policy = saiva_core::AppPolicyEngine::new(false, None, Vec::new());
        let audit = saiva_core::AuditLogger::new(true, audit_path.clone());
        let mut session =
            saiva_core::Session::with_runtime_controls(ExecutionMode::ConfirmAll, policy, audit);
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let plan = RoutePlan::from_config(
            &crate::config::AppConfig::parse("version = 1\n[routing]\nbrain = \"fake:demo\"\n")
                .unwrap(),
        )
        .unwrap();
        let log = run_turn(
            &plan,
            &mut session,
            &mut backends,
            "Click on work profile.",
            Some(stream_of("click #1\ntype \"hello\"\ndone \"typed\"\n")),
        )
        .await
        .unwrap();
        assert_eq!(session.state, SessionState::Confirming);
        assert!(session.resume_goal_after_confirm);
        assert!(
            log.failures.iter().all(|f| !f.contains("failed")),
            "Confirm halt must not be logged as failed: {:?}",
            log.failures
        );
        assert!(
            session.memory.is_empty(),
            "pending Confirm must not persist a failed/cancelled memory turn: {:?}",
            session.memory
        );
        let audit_text = std::fs::read_to_string(&audit_path).unwrap_or_default();
        assert!(
            audit_text.contains("waiting for local Confirm"),
            "audit should record pending Confirm: {audit_text}"
        );
        assert!(
            !audit_text.contains("\"outcome\":\"cancelled\""),
            "Confirm wait must not be audited as cancelled: {audit_text}"
        );
    }

    #[tokio::test]
    async fn speak_only_say_is_reported_as_spoken_reply() {
        let mut session = Session::new(ExecutionMode::Drive);
        let mut backends = saiva_core::FakeDesktop::default().into_backends();
        let mut log = TurnLog::default();
        let reason = run_observed_loop(
            "openai-cua:gpt-5.4",
            &mut session,
            &mut backends,
            "what time is it",
            "",
            &mut log,
            |_p, _h, _j| async { Ok(stream_of("say \"It is noon.\"\n")) },
        )
        .await
        .unwrap();
        assert_eq!(reason.as_deref(), Some("spoken reply"));
        assert!(
            log.reports
                .iter()
                .any(|r| r.outcome == ExecOutcome::Spoken && r.detail.contains("noon")),
            "{log:?}"
        );
    }
}
