use saiva_core::{
    execute_command, CoreError, DesktopBackends, ExecOutcome, ExecutionMode, FakeDesktop,
    ScreenCapture, Session, TakeoverEvent,
};
use saiva_protocol::{Command, GuideShape, MouseButton, Origin};

fn backends_from(
    fake: FakeDesktop,
) -> (
    DesktopBackends,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    let log = fake.input.log.clone();
    (fake.into_backends(), log)
}

fn click() -> Command {
    Command::Click {
        x: 12,
        y: 34,
        button: MouseButton::Left,
        count: 1,
    }
}

#[test]
fn dry_run_plans_without_injecting() {
    let fake = FakeDesktop::default();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::DryRun);
    let report = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    assert_eq!(report.outcome, ExecOutcome::Planned);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn background_uses_cursor_free_click() {
    let fake = FakeDesktop::default();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Background);
    let report = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    assert_eq!(report.outcome, ExecOutcome::Executed);
    let entries = log.lock().unwrap().clone();
    assert!(entries.iter().any(|e| e.starts_with("background_click")));
    assert!(!entries.iter().any(|e| e.starts_with("click ")));
}

#[test]
fn drive_posts_tagged_click_after_calm_guard() {
    let fake = FakeDesktop::default();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Drive);
    let start = std::time::Instant::now();
    let report = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    assert!(start.elapsed() >= std::time::Duration::from_millis(300));
    assert_eq!(report.outcome, ExecOutcome::Executed);
    assert!(log.lock().unwrap().iter().any(|e| e.starts_with("click ")));
}

#[test]
fn guide_draws_and_refuses_input() {
    let fake = FakeDesktop::default();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Guide);
    let guide = Command::Guide(GuideShape::Circle { x: 5, y: 5, r: 4 });
    let report = execute_command(&mut session, &mut backends, &guide, Origin::Model).unwrap();
    assert_eq!(report.outcome, ExecOutcome::Guided);
    let err = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap_err();
    assert!(matches!(err, CoreError::GuideRefusesAct));
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn confirm_all_waits_for_local_physical_confirm() {
    let fake = FakeDesktop::default();
    let hud = fake.hud_handle.clone();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::ConfirmAll);
    let first = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    assert_eq!(first.outcome, ExecOutcome::WaitingConfirm);
    assert!(log.lock().unwrap().is_empty());

    hud.approve_as(Origin::Mcp);
    let denied = execute_command(&mut session, &mut backends, &click(), Origin::Mcp);
    assert!(denied.is_err());

    hud.approve_physical();
    let approved = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    assert_eq!(approved.outcome, ExecOutcome::Executed);
}

#[test]
fn password_element_is_excluded() {
    let fake = FakeDesktop::default();
    let (mut backends, _) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Background);
    let err = execute_command(
        &mut session,
        &mut backends,
        &Command::TypeElement {
            id: 2,
            text: "secret".into(),
        },
        Origin::Model,
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::PasswordExcluded));
}

#[test]
fn esc_twice_hard_stops_and_releases_held_keys() {
    let mut fake = FakeDesktop::default();
    fake.input.held = vec!["shift".into()];
    fake.hooks.queue = vec![TakeoverEvent::Escape, TakeoverEvent::Escape];
    let log = fake.input.log.clone();
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::Drive);
    let err = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap_err();
    assert!(matches!(err, CoreError::Stopped));
    let entries = log.lock().unwrap().clone();
    assert!(entries.iter().any(|e| e == "release shift"));
}

#[test]
fn physical_takeover_pauses_drive() {
    let mut fake = FakeDesktop::default();
    fake.hooks.queue = vec![TakeoverEvent::PhysicalPointer { x: 9, y: 9 }];
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::Drive);
    // Physical takeover pauses when the agent is actively Acting.
    session.state = saiva_core::SessionState::Acting;
    let err = execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap_err();
    assert!(matches!(err, CoreError::Paused));
}

#[test]
fn barge_in_returns_session_to_listening() {
    let mut session = Session::new(ExecutionMode::Drive);
    session.think();
    session.barge_in();
    assert_eq!(session.hud_pill(), saiva_core::HudPill::Listening);
}

#[test]
fn voice_first_onboarding_enters_listening() {
    let mut session = Session::new(ExecutionMode::DryRun);
    session.begin_onboarding();
    assert!(session.onboarding);
    assert_eq!(session.hud_pill(), saiva_core::HudPill::Listening);
    session.complete_onboarding();
    assert!(!session.onboarding);
}

#[test]
fn drive_click_paints_target_cue_and_acting_pill() {
    let fake = FakeDesktop::default();
    let hud = fake.hud_handle.clone();
    let (mut backends, _) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Drive);
    execute_command(&mut session, &mut backends, &click(), Origin::Model).unwrap();
    let inner = hud.inner.lock().unwrap();
    assert_eq!(inner.cue.as_ref().map(|c| (c.0, c.1)), Some((12, 34)));
    assert_eq!(session.hud_pill(), saiva_core::HudPill::Idle);
}

#[test]
fn say_uses_local_tts() {
    let fake = FakeDesktop::default();
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::DryRun);
    let report = execute_command(
        &mut session,
        &mut backends,
        &Command::Say {
            text: "hello".into(),
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(report.outcome, ExecOutcome::Spoken);
    assert!(backends.speech.is_speaking());
}

#[test]
fn private_capture_fails_closed() {
    let mut fake = FakeDesktop::default();
    fake.capture.fail_private = true;
    fake.capture
        .set_private_target(Some("notepad.exe".into()))
        .unwrap();
    let err = fake.capture.capture_frame();
    assert!(err.is_err());
}

trait CaptureExt {
    fn capture_frame(&mut self) -> Result<saiva_core::CapturedFrame, CoreError>;
}

impl CaptureExt for saiva_core::FakeCapture {
    fn capture_frame(&mut self) -> Result<saiva_core::CapturedFrame, CoreError> {
        use saiva_core::ScreenCapture;
        self.capture()
    }
}

#[test]
fn click_element_resolves_to_exact_uia_center_and_blocks_password() {
    let mut fake = FakeDesktop::default();
    fake.accessibility.nodes = vec![
        saiva_core::AccessibilityNode {
            id: 12,
            name: "Send".into(),
            role: "Button".into(),
            is_password: false,
            enabled: true,
            bounds: (1000, 180, 84, 36),
        },
        saiva_core::AccessibilityNode {
            id: 13,
            name: "Password".into(),
            role: "Edit".into(),
            is_password: true,
            enabled: true,
            bounds: (400, 300, 200, 32),
        },
    ];
    let hud = fake.hud_handle.clone();
    let (mut backends, log) = backends_from(fake);
    let mut session = Session::new(ExecutionMode::Drive);

    let cmd = Command::ClickElement {
        id: 12,
        button: MouseButton::Left,
        count: 1,
    };
    let held = execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();
    assert_eq!(held.outcome, ExecOutcome::WaitingConfirm);
    assert!(log.lock().unwrap().is_empty());
    hud.approve_physical();
    let rep = execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();
    assert_eq!(rep.outcome, ExecOutcome::Executed);
    assert!(rep.detail.contains("(1042,198)"), "got: {}", rep.detail);
    let entries = log.lock().unwrap().clone();
    assert!(
        entries.iter().any(|e| e.contains("click 1042 198")),
        "log: {:?}",
        entries
    );

    let pw_cmd = Command::ClickElement {
        id: 13,
        button: MouseButton::Left,
        count: 1,
    };
    let err = execute_command(&mut session, &mut backends, &pw_cmd, Origin::Model).unwrap_err();
    assert!(matches!(err, CoreError::PasswordExcluded));
}

#[test]
fn taken_confirm_decision_runs_the_pending_element_press() {
    let fake = FakeDesktop::default();
    let actions = fake.accessibility.actions.clone();
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::Drive);
    let cmd = Command::PressElement { id: 3 };
    let held = execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();
    assert_eq!(held.outcome, ExecOutcome::WaitingConfirm);
    assert!(actions.lock().unwrap().is_empty());

    let pending = session.pending_command.clone().unwrap();
    let decision = (
        saiva_core::ConfirmDecision::ApprovedPhysical,
        Origin::LocalPhysical,
    );
    let done = saiva_core::execute_confirmed(&mut session, &mut backends, &pending, decision);
    assert_eq!(done.unwrap().outcome, ExecOutcome::Executed);
    assert_eq!(actions.lock().unwrap().as_slice(), ["press #3"]);
}

#[test]
fn confirm_is_dropped_when_the_element_behind_the_id_changes() {
    let mut backends = FakeDesktop::default().into_backends();
    let mut session = Session::new(ExecutionMode::Drive);
    let cmd = Command::PressElement { id: 3 };
    execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();

    let mut changed = FakeDesktop::default().accessibility;
    changed.nodes[2].name = "Delete account".into();
    let actions = changed.actions.clone();
    backends.accessibility = Box::new(changed);
    let decision = (
        saiva_core::ConfirmDecision::ApprovedPhysical,
        Origin::LocalPhysical,
    );
    let res = saiva_core::execute_confirmed(&mut session, &mut backends, &cmd, decision);
    assert!(res.is_err());
    assert!(session.pending_command.is_none());
    assert!(actions.lock().unwrap().is_empty());
}
