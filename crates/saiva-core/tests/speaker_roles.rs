use saiva_core::{
    execute_command, ActiveSpeaker, Command, ExecOutcome, ExecutionMode, FakeDesktop, Origin,
    Session, SpeakerRole,
};

fn speaker(name: &str, role: SpeakerRole) -> ActiveSpeaker {
    ActiveSpeaker {
        id: format!("spk_{name}"),
        name: name.into(),
        role,
    }
}

#[test]
fn readonly_speaker_can_observe_and_speak_but_cannot_act_on_desktop() {
    let mut session = Session::new(ExecutionMode::Drive);
    session.active_speaker = Some(speaker("Viewer", SpeakerRole::ReadOnly));
    let mut backends = FakeDesktop::default().into_backends();

    // Non-desktop command is allowed
    let speak = execute_command(
        &mut session,
        &mut backends,
        &Command::Say {
            text: "hello".into(),
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(speak.outcome, ExecOutcome::Spoken);

    // Desktop input command is denied
    let scroll = execute_command(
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
    .unwrap();
    assert_eq!(scroll.outcome, ExecOutcome::Denied);
    assert!(scroll.detail.contains("read_only"));
}

#[test]
fn guest_speaker_can_do_safe_actions_but_blocked_from_sensitive_actions() {
    let mut session = Session::new(ExecutionMode::Drive);
    session.active_speaker = Some(speaker("Alex", SpeakerRole::Guest));
    let mut backends = FakeDesktop::default().into_backends();

    // Safe non-destructive scroll is allowed
    let scroll = execute_command(
        &mut session,
        &mut backends,
        &Command::Scroll {
            x: None,
            y: None,
            dx: 0,
            dy: -2,
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(scroll.outcome, ExecOutcome::Executed);

    // Sensitive action (app launch / risky chord) is denied for Guest
    let open = execute_command(
        &mut session,
        &mut backends,
        &Command::Open {
            target: "notepad".into(),
            browser: None,
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(open.outcome, ExecOutcome::Denied);
    assert!(open.detail.contains("requires Owner"));

    let risky = execute_command(
        &mut session,
        &mut backends,
        &Command::Press {
            keys: vec!["alt".into(), "f4".into()],
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(risky.outcome, ExecOutcome::Denied);
    assert!(risky.detail.contains("requires Owner"));
}

#[test]
fn owner_speaker_has_full_access_and_still_requires_physical_confirm_for_risky() {
    let mut session = Session::new(ExecutionMode::Drive);
    session.active_speaker = Some(speaker("Sai", SpeakerRole::Owner));
    let mut backends = FakeDesktop::default().into_backends();

    // Safe action executes
    let scroll = execute_command(
        &mut session,
        &mut backends,
        &Command::Scroll {
            x: None,
            y: None,
            dx: 0,
            dy: -2,
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(scroll.outcome, ExecOutcome::Executed);

    // Risky action still requires physical HUD Confirm (never bypassed)
    let risky = execute_command(
        &mut session,
        &mut backends,
        &Command::Press {
            keys: vec!["alt".into(), "f4".into()],
        },
        Origin::LocalUser,
    )
    .unwrap();
    assert_eq!(risky.outcome, ExecOutcome::WaitingConfirm);
}
