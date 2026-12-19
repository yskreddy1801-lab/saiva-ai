use std::thread;
use std::time::Duration;

use saiva_protocol::{Command, GuideShape, Origin};

use crate::audit::{scrub_command, AuditEntry, AuditEventType, AuditOutcome};
use crate::error::CoreError;
use crate::mode::ExecutionMode;
use crate::policy::PolicyDecisionKind;
use crate::safety::{SafetyDecision, CALM_GUARD_MS};
use crate::session::{Session, SessionState};
use crate::takeover::{TakeoverAction, TakeoverEvent};
use crate::traits::DesktopBackends;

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
    // Defensive: drop ASR sentence punctuation from open targets ("notepad.").
    let cleaned_open;
    let cmd = if let Command::Open { target } = cmd {
        cleaned_open = Command::Open {
            target: crate::instant::clean_open_target(target),
        };
        &cleaned_open
    } else {
        cmd
    };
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
    let focused = session
        .focused_id
        .and_then(|id| backends.accessibility.node(id).cloned());
    let sensitive_window = policy_eval.decision.is_sensitive()
        || focused.as_ref().map(|n| n.is_password).unwrap_or(false);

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
            None,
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

    match session
        .gate
        .evaluate(cmd, session.mode, origin, focused.as_ref())
    {
        SafetyDecision::Deny { reason } => {
            if session.mode == ExecutionMode::Guide && cmd.acts_on_desktop() {
                return Err(CoreError::GuideRefusesAct);
            }
            if reason.contains("password") {
                return Err(CoreError::PasswordExcluded);
            }
            return Ok(ExecReport {
                outcome: ExecOutcome::Denied,
                detail: reason,
            });
        }
        SafetyDecision::Confirm { reason } => {
            if session.gate.pending_confirm.is_none() {
                session.gate.pending_confirm = Some(cmd.summary());
                session.pending_command = Some(cmd.clone());
                session.state = SessionState::Confirming;
                backends.hud.show_pill(session.hud_pill())?;
                backends.hud.request_confirm(&cmd.summary())?;
                return Ok(ExecReport {
                    outcome: ExecOutcome::WaitingConfirm,
                    detail: reason,
                });
            }
        }
        SafetyDecision::Allow => {}
    }

    if session.state == SessionState::Confirming {
        if let Some((decision, confirm_origin)) = backends.hud.poll_confirm() {
            match (decision, confirm_origin.can_approve_confirm()) {
                (crate::ConfirmDecision::ApprovedPhysical, true) => {
                    session
                        .gate
                        .approve(confirm_origin)
                        .map_err(CoreError::ConfirmRejected)?;
                    session.state = SessionState::Acting;
                    session.pending_command = None;
                }
                _ => {
                    session.pending_command = None;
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

    session.state = SessionState::Acting;
    session.last_command = Some(cmd.summary());
    session.bump();
    backends.hud.show_pill(session.hud_pill())?;
    tracing::debug!(command = %cmd.summary(), "dispatch");

    let report = dispatch(session, backends, cmd);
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
            None,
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
    Ok(report)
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
                backends.audio.interrupt_playback()?;
                backends.speech.interrupt()?;
            }
            TakeoverAction::None => {}
        }
    }
    Ok(())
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
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                backends.input.click(*x, *y, *button, *count)?;
            } else if background {
                backends.input.background_click(*x, *y)?;
            }
        }
        Command::Double { x, y } => {
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                backends
                    .input
                    .click(*x, *y, saiva_protocol::MouseButton::Left, 2)?;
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
            if session.mode.uses_pointer() {
                backends.input.move_pointer(*x, *y)?;
            }
        }
        Command::Type { text } => {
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
            let (px, py) = backends.input.pointer();
            backends
                .input
                .scroll(x.unwrap_or(px), y.unwrap_or(py), *dx, *dy)?;
        }
        Command::Drag { x1, y1, x2, y2 } => {
            if session.mode.uses_pointer() {
                calm_guard(backends)?;
                backends.input.drag(*x1, *y1, *x2, *y2)?;
            } else if background {
                backends.input.background_click(*x1, *y1)?;
            }
        }
        Command::PressElement { id } => {
            let _ = backends.accessibility.refresh();
            backends.accessibility.press(*id)?;
        }
        Command::TypeElement { id, text } => {
            let _ = backends.accessibility.refresh();
            backends.accessibility.set_value(*id, text)?;
        }
        Command::FocusElement { id } => {
            let _ = backends.accessibility.refresh();
            backends.accessibility.focus(*id)?;
            session.focused_id = Some(*id);
        }
        Command::Open { target } => {
            backends.input.open_target(target)?;
        }
        _ => {}
    }
    Ok(ExecReport {
        outcome: ExecOutcome::Executed,
        detail: cmd.summary(),
    })
}

fn calm_guard(backends: &mut DesktopBackends) -> Result<(), CoreError> {
    let before = backends.input.pointer();
    thread::sleep(Duration::from_millis(CALM_GUARD_MS));
    for event in backends.hooks.poll() {
        if matches!(
            event,
            TakeoverEvent::PhysicalPointer { .. }
                | TakeoverEvent::PhysicalKey { .. }
                | TakeoverEvent::Escape
        ) {
            return Err(CoreError::CalmCancelled);
        }
    }
    let after = backends.input.pointer();
    if before != after {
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
        fake.hooks.queue
            .push(TakeoverEvent::PhysicalPointer { x: 100, y: 120 });
        fake.hooks.queue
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
        assert_ne!(session.state, SessionState::Paused);
    }

    #[test]
    fn physical_takeover_while_acting_still_pauses_execution() {
        let mut fake = FakeDesktop::default();
        fake.hooks.queue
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
}
