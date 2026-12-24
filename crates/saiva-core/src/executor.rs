use std::thread;
use std::time::Duration;

use saiva_protocol::{Command, GuideShape, MouseButton, Origin, ScrollDir};

use crate::audit::{scrub_command, AuditEntry, AuditEventType, AuditOutcome};
use crate::error::CoreError;
use crate::gesture::{interpolate_path, smooth_scroll_steps, MouseSpeed};
use crate::hud::ActionFx;
use crate::mode::ExecutionMode;
use crate::policy::PolicyDecisionKind;
use crate::safety::{SafetyDecision, CALM_GUARD_MS};
use crate::session::{Session, SessionState};
use crate::takeover::{TakeoverAction, TakeoverEvent};
use crate::traits::{ConfirmDecision, DesktopBackends};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecOutcome {
    Planned,
    Executed,
    Guided,
    Spoken,
    Done,
    WaitingConfirm,
    Denied,
}

#[derive(Debug, Clone)]
pub struct ExecReport {
    pub outcome: ExecOutcome,
    pub detail: String,
}

pub fn execute_command(
    session: &mut Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
    origin: Origin,
) -> Result<ExecReport, CoreError> {
    execute_with_decision(session, backends, cmd, origin, None)
}

/// Run the pending command when the caller has already taken the Confirm
/// decision off the HUD (`poll_confirm` hands it out only once).
pub fn execute_confirmed(
    session: &mut Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
    decision: (ConfirmDecision, Origin),
) -> Result<ExecReport, CoreError> {
    execute_with_decision(session, backends, cmd, decision.1, Some(decision))
}

/// Name and role of the element a `#N` action points at.
fn element_identity(backends: &DesktopBackends, cmd: &Command) -> Option<(String, String)> {
    let (Command::ClickElement { id, .. }
    | Command::PressElement { id }
    | Command::TypeElement { id, .. }) = cmd
    else {
        return None;
    };
    backends
        .accessibility
        .node(*id)
        .map(|n| (n.name.clone(), n.role.clone()))
}

fn execute_with_decision(
    session: &mut Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
    origin: Origin,
    decision: Option<(ConfirmDecision, Origin)>,
) -> Result<ExecReport, CoreError> {
    // Defensive: drop ASR sentence punctuation from open targets ("notepad.").
    let cleaned_open;
    let cmd = if let Command::Open { target, browser } = cmd {
        cleaned_open = Command::Open {
            target: if browser.is_some() {
                target.trim().to_string()
            } else {
                crate::instant::clean_open_target(target)
            },
            browser: browser
                .as_ref()
                .map(|name| crate::instant::clean_open_target(name)),
        };
        &cleaned_open
    } else {
        cmd
    };
    backends.input.set_work_cancel(session.cancel.clone());
    backends.hud.set_work_cancel(session.cancel.clone());
    poll_takeover(session, backends)?;
    if session.state == SessionState::Stopped {
        return Err(CoreError::Stopped);
    }
    if session.state == SessionState::Paused {
        return Err(CoreError::Paused);
    }

    let (active_app, active_title) = if session.policy.is_enabled() || session.audit.is_enabled() {
        backends.accessibility.foreground_window()
    } else {
        (None, None)
    };
    let policy_eval = session
        .policy
        .evaluate(active_app.as_deref(), active_title.as_deref());
    // `press #N` / `type #N` act on a freshly walked tree, so walk it before the
    // safety check: `#N` must name the same node for the check and the action.
    if policy_eval.decision != PolicyDecisionKind::Block
        && matches!(
            cmd,
            Command::PressElement { .. } | Command::TypeElement { .. }
        )
    {
        let _ = backends.accessibility.refresh();
    }
    let focused = session
        .focused_id
        .and_then(|id| backends.accessibility.node(id).cloned());
    let target_node = crate::safety::target_node_for_command(
        cmd,
        focused.as_ref(),
        backends.accessibility.cached_nodes(),
    )
    .cloned();
    let sensitive_window = policy_eval.decision.is_sensitive()
        || focused.as_ref().map(node_is_secret).unwrap_or(false)
        || target_node.as_ref().map(node_is_secret).unwrap_or(false)
        || (matches!(cmd, Command::Type { .. } | Command::TypeElement { .. })
            && backends
                .accessibility
                .cached_nodes()
                .iter()
                .any(node_is_secret));

    if policy_eval.decision == PolicyDecisionKind::Block && cmd.acts_on_desktop() {
        let rule_pat = policy_eval
            .matched_rule
            .as_ref()
            .map(|r| r.pattern.as_str())
            .unwrap_or("policy");
        let reason = format!("blocked by app policy ({rule_pat})");
        let _ = session.audit.record(AuditEntry::sanitized(
            AuditEventType::PolicyBlock,
            active_app,
            active_title,
            session.speaker_audit_label(),
            None,
            Some(scrub_command(cmd, true)),
            policy_eval.decision,
            AuditOutcome::Denied,
            Some(&reason),
        ));
        return Ok(ExecReport {
            outcome: ExecOutcome::Denied,
            detail: reason,
        });
    }

    match session.gate.evaluate_with_speaker(
        cmd,
        session.mode,
        origin,
        target_node.as_ref(),
        session.active_speaker.as_ref(),
    ) {
        SafetyDecision::Deny { reason } => {
            if session.mode == ExecutionMode::Guide && cmd.acts_on_desktop() {
                return Err(CoreError::GuideRefusesAct);
            }
            if reason.contains("password") {
                if session.audit.is_enabled() {
                    let _ = session.audit.record(AuditEntry::sanitized(
                        AuditEventType::Command,
                        active_app.clone(),
                        active_title.clone(),
                        session.speaker_audit_label(),
                        None,
                        Some(scrub_command(cmd, true)),
                        policy_eval.decision,
                        AuditOutcome::Denied,
                        Some("password fields are excluded"),
                    ));
                }
                return Err(CoreError::PasswordExcluded);
            }
            return Ok(ExecReport {
                outcome: ExecOutcome::Denied,
                detail: reason,
            });
        }
        SafetyDecision::Confirm { reason } => {
            // A pending Confirm is never implicit approval. A new request must
            // not reuse, replace, or skip the card that is already waiting.
            if decision.is_none() {
                if session.gate.pending_confirm.is_none() {
                    session.gate.pending_confirm = Some(cmd.summary());
                    session.pending_command = Some(cmd.clone());
                    session.pending_target = element_identity(backends, cmd);
                    session.state = SessionState::Confirming;
                    backends.hud.show_pill(session.hud_pill())?;
                    if session.gesture_config.visual_controls {
                        if let Some((x, y)) = cmd.target_coords() {
                            backends.hud.show_action_fx(&ActionFx::ConfirmAnchor {
                                x,
                                y,
                                label: cmd.summary(),
                            })?;
                        }
                    }
                    backends.hud.request_confirm(&cmd.summary())?;
                    return Ok(ExecReport {
                        outcome: ExecOutcome::WaitingConfirm,
                        detail: reason,
                    });
                }
                if session.pending_command.as_ref() != Some(cmd) {
                    session.state = SessionState::Confirming;
                    return Ok(ExecReport {
                        outcome: ExecOutcome::WaitingConfirm,
                        detail: reason,
                    });
                }
                // Same pending command: fall through so a physical HUD click
                // can approve this exact action. A leftover pending flag is
                // never treated as approval by itself.
            }
        }
        SafetyDecision::Allow => {}
    }

    let mut physically_approved = decision.is_some();
    if session.state == SessionState::Confirming {
        let decision = decision.or_else(|| backends.hud.poll_confirm());
        if let Some((decision, confirm_origin)) = decision {
            match (decision, confirm_origin.can_approve_confirm()) {
                (ConfirmDecision::ApprovedPhysical, true) => {
                    physically_approved = true;
                    if session.pending_target != element_identity(backends, cmd) {
                        session.cancel_confirm();
                        if session.gesture_config.visual_controls {
                            backends.hud.show_action_fx(&ActionFx::Clear)?;
                        }
                        return Err(CoreError::Backend(
                            "element changed since Confirm; nothing was done".into(),
                        ));
                    }
                    session
                        .gate
                        .approve(confirm_origin)
                        .map_err(CoreError::ConfirmRejected)?;
                    session.state = SessionState::Acting;
                    session.pending_command = None;
                    if session.gesture_config.visual_controls {
                        backends.hud.show_action_fx(&ActionFx::Clear)?;
                    }
                }
                _ => {
                    // Keep the pending Confirm. A non-physical origin must not
                    // clear the card or let a later action skip it.
                    if session.gesture_config.visual_controls {
                        backends.hud.show_action_fx(&ActionFx::Clear)?;
                    }
                    return Err(CoreError::ConfirmRejected(
                        "only a physical local Confirm click can approve".into(),
                    ));
                }
            }
        } else {
            return Ok(ExecReport {
                outcome: ExecOutcome::WaitingConfirm,
                detail: "waiting for local Confirm".into(),
            });
        }
    }

    // Fresh live check immediately before dispatch. A target shift onto a
    // password box, terminal, UAC prompt, banking/checkout page, or
    // destructive dialog escalates even if plan-time looked safe.
    if cmd.acts_on_desktop() && session.mode != ExecutionMode::DryRun {
        let (live_app, live_title) = backends.accessibility.foreground_window();
        let live_focused = session
            .focused_id
            .and_then(|id| backends.accessibility.node(id).cloned())
            .or_else(|| target_node.clone());
        let live =
            crate::live_safety::LiveTarget::from_parts(live_app, live_title, live_focused.as_ref());
        match crate::live_safety::live_safety_check(
            cmd,
            session.planned_target.as_ref(),
            &live,
            live_focused.as_ref().or(target_node.as_ref()),
        ) {
            SafetyDecision::Deny { reason } => {
                if reason.contains("password") {
                    return Err(CoreError::PasswordExcluded);
                }
                return Ok(ExecReport {
                    outcome: ExecOutcome::Denied,
                    detail: reason,
                });
            }
            SafetyDecision::Confirm { reason } => {
                let shifted = session
                    .planned_target
                    .as_ref()
                    .map(|planned| planned.fingerprint() != live.fingerprint())
                    .unwrap_or(false);
                // A physical Confirm already approved this exact risky action.
                // Re-ask only when the live target itself shifted.
                if physically_approved && !shifted {
                    // keep going
                } else {
                    if session.gate.pending_confirm.is_none() {
                        session.gate.pending_confirm = Some(cmd.summary());
                        session.pending_command = Some(cmd.clone());
                        session.pending_target = element_identity(backends, cmd);
                        session.state = SessionState::Confirming;
                        backends.hud.show_pill(session.hud_pill())?;
                        backends.hud.request_confirm(&cmd.summary())?;
                    } else if session.pending_command.as_ref() != Some(cmd) {
                        session.state = SessionState::Confirming;
                    }
                    return Ok(ExecReport {
                        outcome: ExecOutcome::WaitingConfirm,
                        detail: reason,
                    });
                }
            }
            SafetyDecision::Allow => {
                if session.planned_target.is_none() {
                    session.planned_target = Some(live);
                }
            }
        }
    }

    session.state = SessionState::Acting;
    session.last_command = Some(cmd.summary());
    session.bump();
    backends.hud.show_pill(session.hud_pill())?;
    tracing::debug!(
        command = %scrub_command(cmd, sensitive_window),
        "dispatch"
    );

    let report = preflight(session, backends, cmd)
        .and_then(|()| dispatch(session, backends, cmd))
        .map(|mut rep| {
            if rep.outcome == ExecOutcome::Executed {
                if let Some(suffix) = readback(backends, cmd) {
                    rep.detail.push_str(suffix);
                }
            }
            rep
        });
    if matches!(report, Err(CoreError::PreflightFailed(_))) {
        session.state = SessionState::Idle;
        backends.hud.show_pill(session.hud_pill())?;
    }
    if session.audit.is_enabled() {
        let (event_type, outcome, detail) = match &report {
            Ok(rep) => {
                let oc = match rep.outcome {
                    ExecOutcome::Denied => AuditOutcome::Denied,
                    _ => AuditOutcome::Ok,
                };
                (AuditEventType::Command, oc, rep.detail.clone())
            }
            Err(err) => (AuditEventType::Error, AuditOutcome::Error, err.to_string()),
        };
        let _ = session.audit.record(AuditEntry::sanitized(
            event_type,
            active_app,
            active_title,
            session.speaker_audit_label(),
            None,
            Some(scrub_command(cmd, sensitive_window)),
            policy_eval.decision,
            outcome,
            Some(&detail),
        ));
    }
    let report = report?;
    if session.state != SessionState::Stopped && session.state != SessionState::Paused {
        session.state = SessionState::Idle;
        backends.hud.show_pill(session.hud_pill())?;
    }
    if session.state != SessionState::Confirming {
        session.planned_target = None;
    }
    Ok(report)
}

fn node_is_secret(node: &crate::AccessibilityNode) -> bool {
    if node.is_password {
        return true;
    }
    let name = node.name.to_ascii_lowercase();
    let role = node.role.to_ascii_lowercase();
    role.contains("password")
        || name.contains("password")
        || name.contains("passwd")
        || name
            .split(|c: char| !c.is_alphanumeric())
            .any(|tok| matches!(tok, "pin" | "otp" | "secret" | "passcode"))
}

fn poll_takeover(session: &mut Session, backends: &mut DesktopBackends) -> Result<(), CoreError> {
    for event in backends.hooks.poll() {
        match session.handle_hook_event(&event) {
            TakeoverAction::Pause => {
                backends.input.release_held()?;
            }
            TakeoverAction::HardStop => {
                backends.input.release_held()?;
                backends.hud.clear_guide()?;
                backends.hud.clear_target_cue()?;
                if session.gesture_config.visual_controls {
                    backends.hud.show_action_fx(&ActionFx::Clear)?;
                }
                backends.audio.interrupt_playback()?;
                backends.speech.interrupt()?;
            }
            TakeoverAction::None => {}
        }
    }
    Ok(())
}

/// Check takeover hooks mid-gesture; returns `Err(CoreError::Stopped | Paused)`
/// immediately if the user touched the mouse or keyboard.
fn check_mid_gesture_takeover(
    session: &mut Session,
    backends: &mut DesktopBackends,
) -> Result<(), CoreError> {
    poll_takeover(session, backends)?;
    if session.state == SessionState::Stopped {
        return Err(CoreError::Stopped);
    }
    if session.state == SessionState::Paused {
        return Err(CoreError::Paused);
    }
    Ok(())
}

/// Right before a click or keystroke, check the desktop still matches the
/// observation the plan was made from.
fn preflight(
    session: &Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
) -> Result<(), CoreError> {
    if matches!(session.mode, ExecutionMode::DryRun | ExecutionMode::Guide) {
        return Ok(());
    }
    let Some(observed) = session.observation.as_ref() else {
        return Ok(());
    };
    let target = match cmd {
        Command::Click { x, y, .. } | Command::Double { x, y } => {
            crate::PreflightTarget::Pointer(*x, *y)
        }
        Command::Drag { x1, y1, .. } => crate::PreflightTarget::Pointer(*x1, *y1),
        Command::ClickElement { id, .. } => {
            backends
                .accessibility
                .node(*id)
                .map_or(crate::PreflightTarget::Keys, |n| {
                    crate::PreflightTarget::Element(
                        n.bounds.0 + n.bounds.2 / 2,
                        n.bounds.1 + n.bounds.3 / 2,
                    )
                })
        }
        // The OS handles these whatever has focus, so a closed popup is fine.
        Command::Press { keys } if crate::is_global_hotkey(keys) => return Ok(()),
        Command::Type { .. } | Command::Press { .. } => crate::PreflightTarget::Keys,
        _ => return Ok(()),
    };
    match backends.capture.probe_window(observed.hwnd, target.point()) {
        Some(probe) => {
            crate::evaluate_preflight(observed, &probe, target).map_err(CoreError::PreflightFailed)
        }
        None => Ok(()),
    }
}

/// Best-effort check that typed text landed. One short retry covers apps that
/// process injected keystrokes asynchronously.
fn readback(backends: &mut DesktopBackends, cmd: &Command) -> Option<&'static str> {
    let (id, text) = match cmd {
        Command::Type { text } => (None, text),
        Command::TypeElement { id, text } => (Some(*id), text),
        _ => return None,
    };
    let mut suffix = crate::readback_suffix(text, &backends.accessibility.read_value(id)?);
    if suffix == Some(crate::READBACK_MISMATCH) {
        thread::sleep(Duration::from_millis(150));
        suffix = crate::readback_suffix(text, &backends.accessibility.read_value(id)?);
    }
    suffix
}

fn dispatch(
    session: &mut Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
) -> Result<ExecReport, CoreError> {
    match cmd {
        Command::Say { text } => {
            backends.hud.show_status(text)?;
            backends.speech.speak(text)?;
            Ok(ExecReport {
                outcome: ExecOutcome::Spoken,
                detail: text.clone(),
            })
        }
        Command::Done { summary } => Ok(ExecReport {
            outcome: ExecOutcome::Done,
            detail: summary.clone().unwrap_or_else(|| "done".into()),
        }),
        Command::Wait { ms } => {
            if session.mode != ExecutionMode::DryRun {
                thread::sleep(Duration::from_millis(u64::from(*ms).min(10_000)));
            }
            Ok(ExecReport {
                outcome: ExecOutcome::Planned,
                detail: format!("wait {ms}"),
            })
        }
        Command::Guide(shape) => {
            if matches!(shape, GuideShape::Clear) {
                backends.hud.clear_guide()?;
            } else {
                backends.hud.draw_guide(shape)?;
            }
            Ok(ExecReport {
                outcome: ExecOutcome::Guided,
                detail: cmd.summary(),
            })
        }
        other if session.mode == ExecutionMode::DryRun => Ok(ExecReport {
            outcome: ExecOutcome::Planned,
            detail: other.summary(),
        }),
        other if session.mode == ExecutionMode::Guide => {
            let _ = other;
            Err(CoreError::GuideRefusesAct)
        }
        other => act(session, backends, other),
    }
}

fn act(
    session: &mut Session,
    backends: &mut DesktopBackends,
    cmd: &Command,
) -> Result<ExecReport, CoreError> {
    let background = session.mode == ExecutionMode::Background;
    let visual = session.gesture_config.visual_controls;
    let gestures = session.gesture_config.gestures;
    let speed = session.gesture_config.mouse_speed;
    let park_pointer = session.gesture_config.park_pointer;

    let saved_pointer = if park_pointer && session.mode.uses_pointer() && is_pointer_action(cmd) {
        Some(backends.input.actual_pointer())
    } else {
        None
    };

    match cmd {
        Command::Click {
            x,
            y,
            button,
            count,
        } => {
            backends.hud.show_target_cue(&crate::TargetCue {
                x: *x,
                y: *y,
                label: format!("#{count}"),
            })?;
            if visual {
                let fx = if *count == 2 && *button == MouseButton::Left {
                    ActionFx::DoubleClick { x: *x, y: *y }
                } else {
                    ActionFx::Click {
                        x: *x,
                        y: *y,
                        button: *button,
                    }
                };
                backends.hud.show_action_fx(&fx)?;
            }
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                if gestures {
                    glide_to(session, backends, *x, *y, speed)?;
                }
                backends.input.click(*x, *y, *button, *count)?;
            } else if background {
                backends.input.background_click(*x, *y)?;
            }
        }
        Command::Double { x, y } => {
            if visual {
                backends
                    .hud
                    .show_action_fx(&ActionFx::DoubleClick { x: *x, y: *y })?;
            }
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                if gestures {
                    glide_to(session, backends, *x, *y, speed)?;
                }
                backends.input.click(*x, *y, MouseButton::Left, 2)?;
            } else if background {
                backends.input.background_click(*x, *y)?;
            }
        }
        Command::Move { x, y } => {
            backends.hud.show_target_cue(&crate::TargetCue {
                x: *x,
                y: *y,
                label: "move".into(),
            })?;
            if visual {
                backends
                    .hud
                    .show_action_fx(&ActionFx::Move { x: *x, y: *y })?;
            }
            if session.mode.uses_pointer() {
                if gestures {
                    glide_to(session, backends, *x, *y, speed)?;
                } else {
                    backends.input.move_pointer(*x, *y)?;
                }
            }
        }
        Command::Hover { x, y } => {
            backends.hud.show_target_cue(&crate::TargetCue {
                x: *x,
                y: *y,
                label: "hover".into(),
            })?;
            if visual {
                backends
                    .hud
                    .show_action_fx(&ActionFx::Hover { x: *x, y: *y })?;
            }
            if session.mode.uses_pointer() {
                if gestures {
                    glide_to(session, backends, *x, *y, speed)?;
                } else {
                    backends.input.move_pointer(*x, *y)?;
                }
                // Brief hover dwell with takeover checks so tooltips/menus open cleanly.
                for _ in 0..3 {
                    thread::sleep(Duration::from_millis(40));
                    check_mid_gesture_takeover(session, backends)?;
                }
            }
        }
        Command::Type { text } => {
            if visual {
                backends.hud.show_action_fx(&ActionFx::Type {
                    label: "Typing…".into(),
                })?;
            }
            if session.cancel.is_requested() {
                return Err(CoreError::Stopped);
            }
            backends.input.type_text(text)?;
        }
        Command::Press { keys } => {
            backends.input.press_keys(keys)?;
        }
        Command::Hold { key } => {
            backends.input.hold_key(key)?;
        }
        Command::Release { key } => {
            backends.input.release_key(key)?;
        }
        Command::Scroll { x, y, dx, dy } => {
            let (px, py) = if gestures {
                backends.input.actual_pointer()
            } else {
                backends.input.pointer()
            };
            let tx = x.unwrap_or(px);
            let ty = y.unwrap_or(py);
            if visual {
                backends.hud.show_action_fx(&ActionFx::Scroll {
                    x: tx,
                    y: ty,
                    dx: *dx,
                    dy: *dy,
                })?;
            }
            if gestures {
                smooth_scroll(session, backends, tx, ty, *dx, *dy, speed)?;
            } else {
                backends.input.scroll(tx, ty, *dx, *dy)?;
            }
        }
        Command::Swipe { dir, amount } => {
            let (dx, dy) = match dir {
                ScrollDir::Up => (0, *amount),
                ScrollDir::Down => (0, -*amount),
                ScrollDir::Left => (-*amount, 0),
                ScrollDir::Right => (*amount, 0),
            };
            let (tx, ty) = backends.input.actual_pointer();
            if visual {
                backends.hud.show_action_fx(&ActionFx::Scroll {
                    x: tx,
                    y: ty,
                    dx,
                    dy,
                })?;
            }
            if gestures {
                smooth_scroll(session, backends, tx, ty, dx, dy, speed)?;
            } else {
                backends.input.scroll(tx, ty, dx, dy)?;
            }
        }
        Command::Drag { x1, y1, x2, y2 } => {
            if visual {
                backends.hud.show_action_fx(&ActionFx::Drag {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                })?;
            }
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                if gestures {
                    stepped_drag(session, backends, *x1, *y1, *x2, *y2, speed)?;
                } else {
                    backends.input.drag(*x1, *y1, *x2, *y2)?;
                }
            } else if background {
                backends.input.background_click(*x1, *y1)?;
            }
        }
        Command::ClickElement { id, button, count } => {
            let node = backends.accessibility.node(*id).cloned().ok_or_else(|| {
                CoreError::Backend(format!("accessibility element #{id} not found"))
            })?;
            if node.is_password {
                return Err(CoreError::PasswordExcluded);
            }
            let (bx, by, bw, bh) = node.bounds;
            if bw <= 0 || bh <= 0 {
                return Err(CoreError::Backend(format!(
                    "accessibility element #{id} has empty bounds"
                )));
            }
            let cx = bx + bw / 2;
            let cy = by + bh / 2;
            backends.hud.show_target_cue(&crate::TargetCue {
                x: cx,
                y: cy,
                label: format!("#{id}"),
            })?;
            if visual {
                let fx = if *count == 2 && *button == MouseButton::Left {
                    ActionFx::DoubleClick { x: cx, y: cy }
                } else {
                    ActionFx::Click {
                        x: cx,
                        y: cy,
                        button: *button,
                    }
                };
                backends.hud.show_action_fx(&fx)?;
            }
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                if gestures {
                    glide_to(session, backends, cx, cy, speed)?;
                }
                backends.input.click(cx, cy, *button, *count)?;
            } else if background {
                backends.input.background_click(cx, cy)?;
            }
            if let Some((rx, ry)) = saved_pointer {
                if check_mid_gesture_takeover(session, backends).is_ok() {
                    if gestures {
                        let _ = glide_to(session, backends, rx, ry, MouseSpeed::Fast);
                    } else {
                        let _ = backends.input.move_pointer(rx, ry);
                    }
                }
            }
            return Ok(ExecReport {
                outcome: ExecOutcome::Executed,
                detail: format!("{} @ ({cx},{cy})", cmd.summary()),
            });
        }
        Command::PressElement { id } => {
            // Never let the backend re-walk and act on a node safety has not seen.
            if backends.accessibility.node(*id).is_none() {
                return Err(CoreError::MissingElement(*id));
            }
            backends.accessibility.press(*id)?;
        }
        Command::TypeElement { id, text } => {
            if visual {
                backends.hud.show_action_fx(&ActionFx::Type {
                    label: "Typing…".into(),
                })?;
            }
            if backends.accessibility.node(*id).is_none() {
                return Err(CoreError::MissingElement(*id));
            }
            backends.accessibility.set_value(*id, text)?;
        }
        Command::FocusElement { id } => {
            let _ = backends.accessibility.refresh();
            backends.accessibility.focus(*id)?;
            session.focused_id = Some(*id);
        }
        Command::Open { target, browser } => {
            if let Some(browser) = browser {
                crate::validate_browser_launch(target, browser).map_err(CoreError::Backend)?;
                backends.input.open_url_in_browser(target, browser)?;
            } else {
                backends.input.open_target(target)?;
            }
        }
        _ => {}
    }

    if let Some((rx, ry)) = saved_pointer {
        // Restore the user's parked cursor unless they took over mid-action.
        if check_mid_gesture_takeover(session, backends).is_ok() {
            if gestures {
                let _ = glide_to(session, backends, rx, ry, MouseSpeed::Fast);
            } else {
                let _ = backends.input.move_pointer(rx, ry);
            }
        }
    }

    Ok(ExecReport {
        outcome: ExecOutcome::Executed,
        detail: cmd.summary(),
    })
}

fn is_pointer_action(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Click { .. }
            | Command::ClickElement { .. }
            | Command::Double { .. }
            | Command::Move { .. }
            | Command::Hover { .. }
            | Command::Drag { .. }
            | Command::Scroll { .. }
            | Command::Swipe { .. }
    )
}

/// Smooth cubic ease-out pointer glide with takeover checks between every step.
fn glide_to(
    session: &mut Session,
    backends: &mut DesktopBackends,
    target_x: i32,
    target_y: i32,
    speed: MouseSpeed,
) -> Result<(), CoreError> {
    let start = backends.input.actual_pointer();
    let steps = speed.steps();
    let pts = interpolate_path(start, (target_x, target_y), steps);
    let step_ms = (speed.glide_duration_ms() / (pts.len() as u64).max(1)).max(4);
    for (px, py) in pts {
        check_mid_gesture_takeover(session, backends)?;
        backends.input.move_pointer(px, py)?;
        thread::sleep(Duration::from_millis(step_ms));
    }
    Ok(())
}

/// Real stepped animated drag: glide to start, press, interpolate intermediate
/// moves with takeover checks, settle, and release (always releasing on abort).
fn stepped_drag(
    session: &mut Session,
    backends: &mut DesktopBackends,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    speed: MouseSpeed,
) -> Result<(), CoreError> {
    glide_to(session, backends, x1, y1, speed)?;
    backends.input.mouse_down(x1, y1, MouseButton::Left)?;
    thread::sleep(Duration::from_millis(20));
    let pts = interpolate_path((x1, y1), (x2, y2), speed.steps());
    let step_ms = (speed.glide_duration_ms() / (pts.len() as u64).max(1)).max(6);
    let mut last = (x1, y1);
    for (px, py) in pts {
        if let Err(err) = check_mid_gesture_takeover(session, backends) {
            let _ = backends.input.mouse_up(last.0, last.1, MouseButton::Left);
            return Err(err);
        }
        if let Err(err) = backends.input.move_pointer(px, py) {
            let _ = backends.input.mouse_up(last.0, last.1, MouseButton::Left);
            return Err(err);
        }
        last = (px, py);
        thread::sleep(Duration::from_millis(step_ms));
    }
    thread::sleep(Duration::from_millis(30));
    backends.input.mouse_up(x2, y2, MouseButton::Left)
}

/// Multi-step eased scroll swipe with takeover checks between increments.
fn smooth_scroll(
    session: &mut Session,
    backends: &mut DesktopBackends,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    speed: MouseSpeed,
) -> Result<(), CoreError> {
    glide_to(session, backends, x, y, speed)?;
    let max_chunks = match speed {
        MouseSpeed::Slow => 8,
        MouseSpeed::Normal => 5,
        MouseSpeed::Fast => 3,
    };
    let step_ms = match speed {
        MouseSpeed::Slow => 35,
        MouseSpeed::Normal => 20,
        MouseSpeed::Fast => 10,
    };
    let dy_steps = smooth_scroll_steps(dy, max_chunks);
    let dx_steps = smooth_scroll_steps(dx, max_chunks);
    let count = dy_steps.len().max(dx_steps.len());
    for i in 0..count {
        check_mid_gesture_takeover(session, backends)?;
        let sdx = dx_steps.get(i).copied().unwrap_or(0);
        let sdy = dy_steps.get(i).copied().unwrap_or(0);
        backends.input.scroll(x, y, sdx, sdy)?;
        if i + 1 < count {
            thread::sleep(Duration::from_millis(step_ms));
        }
    }
    Ok(())
}

/// Maximum Manhattan pixel jitter tolerated during calm_guard before treating
/// pointer movement as an intentional human takeover (avoids 1-3px optical
/// mouse sensor jitter cancelling valid clicks).
const CALM_GUARD_JITTER_PX: i32 = 8;

fn pointer_moved_significantly(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() + (a.1 - b.1).abs() > CALM_GUARD_JITTER_PX
}

fn calm_guard(backends: &mut DesktopBackends) -> Result<(), CoreError> {
    let before = backends.input.pointer();
    thread::sleep(Duration::from_millis(CALM_GUARD_MS));
    for event in backends.hooks.poll() {
        match event {
            TakeoverEvent::PhysicalKey { .. } | TakeoverEvent::Escape => {
                return Err(CoreError::CalmCancelled);
            }
            TakeoverEvent::PhysicalPointer { x, y } => {
                if pointer_moved_significantly(before, (x, y)) {
                    return Err(CoreError::CalmCancelled);
                }
            }
            TakeoverEvent::SyntheticIgnored => {}
        }
    }
    let after = backends.input.pointer();
    if pointer_moved_significantly(before, after) {
        return Err(CoreError::CalmCancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeDesktop;

    #[test]
    fn queued_mouse_bumps_while_thinking_or_listening_do_not_pause_execution() {
        let mut fake = FakeDesktop::default();
        fake.hooks
            .queue
            .push(TakeoverEvent::PhysicalPointer { x: 100, y: 120 });
        fake.hooks
            .queue
            .push(TakeoverEvent::PhysicalKey { key: "65".into() });
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::DryRun);
        session.listen();
        session.think();

        let report = execute_command(
            &mut session,
            &mut backends,
            &Command::Scroll {
                x: None,
                y: None,
                dx: 0,
                dy: -3,
            },
            Origin::LocalUser,
        )
        .expect("queued mouse bumps while Thinking must not pause");
        assert_eq!(report.outcome, ExecOutcome::Planned);
        assert!(!pointer_moved_significantly((500, 500), (503, 502)));
        assert!(pointer_moved_significantly((500, 500), (520, 500)));
        assert_ne!(session.state, SessionState::Paused);
    }

    #[test]
    fn physical_takeover_while_acting_still_pauses_execution() {
        let mut fake = FakeDesktop::default();
        fake.hooks
            .queue
            .push(TakeoverEvent::PhysicalPointer { x: 200, y: 240 });
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::DryRun);
        session.listen();
        session.state = SessionState::Acting;

        let err = execute_command(
            &mut session,
            &mut backends,
            &Command::Scroll {
                x: None,
                y: None,
                dx: 0,
                dy: -3,
            },
            Origin::LocalUser,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Paused));
        assert_eq!(session.state, SessionState::Paused);
        assert!(session.yield_resume_at.is_some());
    }

    #[test]
    fn flag_off_parity_emits_no_action_fx_and_uses_direct_drag() {
        let fake = FakeDesktop::default();
        let hud_inner = fake.hud_handle.inner.clone();
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        assert!(!session.gesture_config.visual_controls);
        assert!(!session.gesture_config.gestures);

        execute_command(
            &mut session,
            &mut backends,
            &Command::Drag {
                x1: 10,
                y1: 20,
                x2: 110,
                y2: 120,
            },
            Origin::LocalUser,
        )
        .unwrap();

        assert!(hud_inner.lock().unwrap().fx.is_empty());
        assert_eq!(*input_log.lock().unwrap(), vec!["drag 10 20 110 120"]);
    }

    #[test]
    fn visual_controls_emits_action_fx_and_confirm_anchor() {
        let fake = FakeDesktop::default();
        let hud_inner = fake.hud_handle.inner.clone();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        session.gesture_config.visual_controls = true;

        execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 300,
                y: 200,
                button: MouseButton::Right,
                count: 1,
            },
            Origin::LocalUser,
        )
        .unwrap();
        execute_command(
            &mut session,
            &mut backends,
            &Command::Hover { x: 400, y: 250 },
            Origin::LocalUser,
        )
        .unwrap();
        execute_command(
            &mut session,
            &mut backends,
            &Command::Type {
                text: "hello".into(),
            },
            Origin::LocalUser,
        )
        .unwrap();

        let fx = hud_inner.lock().unwrap().fx.clone();
        assert!(fx.contains(&ActionFx::Click {
            x: 300,
            y: 200,
            button: MouseButton::Right,
        }));
        assert!(fx.contains(&ActionFx::Hover { x: 400, y: 250 }));
        assert!(fx.contains(&ActionFx::Type {
            label: "Typing…".into(),
        }));

        // ConfirmAll mode should emit ConfirmAnchor with target coordinates.
        session.mode = ExecutionMode::ConfirmAll;
        let report = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 50,
                y: 60,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::Model,
        )
        .unwrap();
        assert_eq!(report.outcome, ExecOutcome::WaitingConfirm);
        let fx2 = hud_inner.lock().unwrap().fx.clone();
        assert!(fx2
            .iter()
            .any(|e| matches!(e, ActionFx::ConfirmAnchor { x: 50, y: 60, .. })));
    }

    #[test]
    fn gestures_stepped_drag_smooth_scroll_and_park_pointer() {
        let mut fake = FakeDesktop::default();
        fake.input.pointer = (10, 10);
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        session.gesture_config.gestures = true;
        session.gesture_config.mouse_speed = MouseSpeed::Fast;
        session.gesture_config.park_pointer = true;

        execute_command(
            &mut session,
            &mut backends,
            &Command::Drag {
                x1: 50,
                y1: 50,
                x2: 200,
                y2: 200,
            },
            Origin::LocalUser,
        )
        .unwrap();

        let log = input_log.lock().unwrap().clone();
        assert!(log.iter().any(|l| l == "mouse_down 50 50 Left"));
        assert!(log.iter().any(|l| l == "mouse_up 200 200 Left"));
        // Multiple intermediate moves during glide + drag + restore.
        let move_count = log.iter().filter(|l| l.starts_with("move ")).count();
        assert!(move_count >= 16, "expected stepped moves, got {move_count}");
        // Parked pointer should restore back to (10, 10).
        assert_eq!(backends.input.pointer(), (10, 10));

        // Swipe command splits into multiple scroll increments summing to -6.
        input_log.lock().unwrap().clear();
        execute_command(
            &mut session,
            &mut backends,
            &Command::Swipe {
                dir: ScrollDir::Down,
                amount: 6,
            },
            Origin::LocalUser,
        )
        .unwrap();
        let slog = input_log.lock().unwrap().clone();
        let scroll_lines: Vec<_> = slog.iter().filter(|l| l.starts_with("scroll ")).collect();
        assert_eq!(scroll_lines.len(), 3);
    }

    #[test]
    fn mid_drag_takeover_releases_mouse_button_and_pauses() {
        // Inject a custom TakeoverHooks that fires PhysicalPointer on the 3rd poll
        // (after calm_guard and glide_to start, right in the middle of stepped_drag).
        struct DelayedTakeover {
            polls: usize,
        }
        impl crate::TakeoverHooks for DelayedTakeover {
            fn poll(&mut self) -> Vec<TakeoverEvent> {
                self.polls += 1;
                if self.polls == 12 {
                    vec![TakeoverEvent::PhysicalPointer { x: 999, y: 999 }]
                } else {
                    Vec::new()
                }
            }
        }

        let fake = FakeDesktop::default();
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        backends.hooks = Box::new(DelayedTakeover { polls: 0 });
        let mut session = Session::new(ExecutionMode::Drive);
        session.gesture_config.gestures = true;
        session.gesture_config.mouse_speed = MouseSpeed::Fast;

        let err = execute_command(
            &mut session,
            &mut backends,
            &Command::Drag {
                x1: 50,
                y1: 50,
                x2: 400,
                y2: 400,
            },
            Origin::LocalUser,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Paused));
        assert_eq!(session.state, SessionState::Paused);
        let log = input_log.lock().unwrap().clone();
        assert!(log.iter().any(|l| l.starts_with("mouse_down ")));
        // Mouse button MUST be released on mid-drag abort.
        assert!(log.iter().any(|l| l.starts_with("mouse_up ")));
    }

    #[test]
    fn pending_confirm_is_not_reused_as_approval_for_a_later_risky_action() {
        let fake = FakeDesktop::default();
        let actions = fake.accessibility.actions.clone();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let first = execute_command(
            &mut session,
            &mut backends,
            &Command::PressElement { id: 3 },
            Origin::Model,
        )
        .unwrap();
        assert_eq!(first.outcome, ExecOutcome::WaitingConfirm);
        session.think();
        assert_eq!(session.state, SessionState::Confirming);
        let second = execute_command(
            &mut session,
            &mut backends,
            &Command::Press {
                keys: vec!["enter".into()],
            },
            Origin::Model,
        )
        .unwrap();
        assert_eq!(second.outcome, ExecOutcome::WaitingConfirm);
        assert!(actions.lock().unwrap().is_empty());
        assert_eq!(
            session.pending_command,
            Some(Command::PressElement { id: 3 })
        );
    }

    #[test]
    fn type_text_stops_when_work_cancel_is_requested() {
        let fake = FakeDesktop::default();
        let log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        session.cancel.request();
        let err = execute_command(
            &mut session,
            &mut backends,
            &Command::Type {
                text: "hello world".into(),
            },
            Origin::LocalUser,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Stopped));
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn fake_hotkey_and_stop_poll_toggle_once() {
        let mut fake = FakeDesktop::default();
        fake.hooks.hotkey_triggered = true;
        fake.hud_handle.inner.lock().unwrap().stop_requested = true;
        let mut backends = fake.into_backends();
        assert!(backends.hooks.poll_hotkey());
        assert!(!backends.hooks.poll_hotkey());
        assert!(backends.hud.poll_stop());
        assert!(!backends.hud.poll_stop());
    }

    /// Hook stub that mimics the Windows low-level mouse hook during a smooth
    /// glide: every poll reports the agent's own glide steps exactly as the
    /// hook classifies them (synthetic = injected / marked, otherwise a
    /// physical pointer event).
    struct GlideEchoHooks {
        synthetic: bool,
        polls: usize,
        physical_on_poll: Option<usize>,
    }

    impl crate::TakeoverHooks for GlideEchoHooks {
        fn poll(&mut self) -> Vec<TakeoverEvent> {
            self.polls += 1;
            if self.physical_on_poll == Some(self.polls) {
                return vec![TakeoverEvent::PhysicalPointer { x: 777, y: 333 }];
            }
            if self.polls <= 2 {
                // calm_guard window: nothing moved yet.
                return Vec::new();
            }
            if self.synthetic {
                vec![TakeoverEvent::SyntheticIgnored]
            } else {
                // Pre-fix Windows classification: injected glide step seen as physical.
                vec![TakeoverEvent::PhysicalPointer { x: 10, y: 10 }]
            }
        }
    }

    fn glide_click_session() -> Session {
        let mut session = Session::new(ExecutionMode::Drive);
        session.gesture_config.gestures = true;
        session.gesture_config.mouse_speed = MouseSpeed::Fast;
        session.listen();
        session
    }

    #[test]
    fn synthetic_glide_then_click_completes_without_false_takeover_pause() {
        let fake = FakeDesktop::default();
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        backends.hooks = Box::new(GlideEchoHooks {
            synthetic: true,
            polls: 0,
            physical_on_poll: None,
        });
        let mut session = glide_click_session();

        let report = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 47,
                y: 398,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::LocalUser,
        )
        .expect("synthetic glide steps must never pause the session before the click");
        assert_eq!(report.outcome, ExecOutcome::Executed);
        assert_ne!(session.state, SessionState::Paused);
        let log = input_log.lock().unwrap().clone();
        assert!(
            log.iter().filter(|l| l.starts_with("move ")).count() >= 2,
            "glide should emit intermediate moves: {log:?}"
        );
        assert!(
            log.iter().any(|l| l.starts_with("click 47 398")),
            "click must actually be delivered: {log:?}"
        );

        // A second click right after must also run (session not left paused).
        let report2 = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 47,
                y: 156,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::LocalUser,
        )
        .expect("second synthetic glide + click must not be paused");
        assert_eq!(report2.outcome, ExecOutcome::Executed);
    }

    #[test]
    fn glide_steps_misclassified_as_physical_reproduce_paused_click_bug() {
        // Documents the live failure: if injected glide steps are reported as
        // PhysicalPointer, the click aborts with the paused error.
        let fake = FakeDesktop::default();
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        backends.hooks = Box::new(GlideEchoHooks {
            synthetic: false,
            polls: 0,
            physical_on_poll: None,
        });
        let mut session = glide_click_session();
        let err = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 47,
                y: 398,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::LocalUser,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Paused));
        let log = input_log.lock().unwrap().clone();
        assert!(!log.iter().any(|l| l.starts_with("click ")));
    }

    #[test]
    fn physical_mouse_movement_mid_glide_still_aborts_click_and_pauses() {
        let fake = FakeDesktop::default();
        let input_log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        backends.hooks = Box::new(GlideEchoHooks {
            synthetic: true,
            polls: 0,
            physical_on_poll: Some(6),
        });
        let mut session = glide_click_session();
        let err = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 47,
                y: 398,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::LocalUser,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Paused));
        assert_eq!(session.state, SessionState::Paused);
        let log = input_log.lock().unwrap().clone();
        assert!(
            !log.iter().any(|l| l.starts_with("click ")),
            "physical takeover mid-glide must abort before the click: {log:?}"
        );
    }

    #[test]
    fn live_target_shift_to_checkout_escalates_to_confirm() {
        let mut fake = FakeDesktop::default();
        fake.accessibility.foreground_app = Some("msedge.exe".into());
        fake.accessibility.foreground_title = Some("Checkout — Pay now".into());
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        session.planned_target = Some(crate::LiveTarget {
            app: Some("notepad.exe".into()),
            title: Some("Untitled".into()),
            url_hint: Some("Untitled".into()),
            focused_role: Some("edit".into()),
            focused_name: Some("Text".into()),
            focused_password: false,
        });
        let report = execute_command(
            &mut session,
            &mut backends,
            &Command::Click {
                x: 20,
                y: 20,
                button: MouseButton::Left,
                count: 1,
            },
            Origin::LocalUser,
        )
        .unwrap();
        assert_eq!(report.outcome, ExecOutcome::WaitingConfirm);
        assert_eq!(session.state, SessionState::Confirming);
        assert!(session.gate.pending_confirm.is_some());
    }

    #[test]
    fn browser_targeted_open_uses_same_confirm_and_audit_path_as_open() {
        let fake = FakeDesktop::default();
        let log = fake.input.log.clone();
        let mut backends = fake.into_backends();
        let dir = tempfile::tempdir().unwrap();
        let audit_path = dir.path().join("audit.jsonl");
        let mut session = Session::with_runtime_controls(
            ExecutionMode::ConfirmAll,
            crate::policy::AppPolicyEngine::default(),
            crate::audit::AuditLogger::new(true, audit_path.clone()),
        );
        let cmd = Command::Open {
            target: "https://youtube.com".into(),
            browser: Some("Google Chrome".into()),
        };
        let held = execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();
        assert_eq!(held.outcome, ExecOutcome::WaitingConfirm);
        assert!(log.lock().unwrap().is_empty());

        session.gate.approve(Origin::LocalPhysical).unwrap();
        let ran = execute_confirmed(
            &mut session,
            &mut backends,
            &cmd,
            (ConfirmDecision::ApprovedPhysical, Origin::LocalPhysical),
        )
        .unwrap();
        assert_eq!(ran.outcome, ExecOutcome::Executed);
        assert_eq!(
            log.lock().unwrap().as_slice(),
            ["open https://youtube.com in Google Chrome"]
        );
        assert!(ran.detail.contains("https://youtube.com"));
        assert!(ran.detail.contains("Google Chrome"));
        let audit = std::fs::read_to_string(&audit_path).unwrap();
        assert!(audit.contains("https://youtube.com"));
        assert!(audit.contains("Google Chrome"));
    }
}
