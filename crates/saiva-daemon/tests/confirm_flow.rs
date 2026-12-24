use std::sync::{Mutex, OnceLock};

use saiva_core::{
    ActiveSpeaker, ExecutionMode, FakeAccessibility, FakeDesktop, FakeHud, SessionState,
    SpeakerRole,
};
use saiva_daemon::Owner;
use saiva_protocol::{IpcMethod, IpcRequest, Origin};
use serde_json::json;

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct Harness {
    owner: Owner,
    hud: FakeHud,
    actions: std::sync::Arc<Mutex<Vec<String>>>,
    input: std::sync::Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Harness {
    fn start() -> Self {
        let guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
        std::env::set_var("SAIVA_STT", "fixture");
        std::env::set_var("SAIVA_BRAIN", "fake:demo");
        std::env::remove_var("SAIVA_AUDIT_LOG");
        std::fs::write(dir.path().join("onboarding.done"), b"1").unwrap();

        let fake = FakeDesktop::default();
        let hud = fake.hud_handle.clone();
        let actions = fake.accessibility.actions.clone();
        let input = fake.input.log.clone();
        let owner = Owner::start_with_backends(ExecutionMode::Drive, fake.into_backends())
            .expect("owner start");
        Self {
            owner,
            hud,
            actions,
            input,
            _dir: dir,
            _guard: guard,
        }
    }

    async fn act(&mut self, command: &str) -> serde_json::Value {
        let resp = self
            .owner
            .handle(IpcRequest::new(
                "act",
                IpcMethod::Act,
                json!({ "command": command }),
            ))
            .await;
        assert!(resp.ok, "{resp:?}");
        resp.result.unwrap()
    }
}

#[tokio::test]
async fn approved_confirm_is_consumed_once_and_runs_via_execute_confirmed() {
    let mut h = Harness::start();
    let held = h.act("press #3").await;
    assert_eq!(held["waiting_confirm"], true);
    assert_eq!(h.owner.session.state, SessionState::Confirming);
    assert!(h.actions.lock().unwrap().is_empty());

    h.hud.approve_physical();
    h.owner.poll_local().await;

    assert_eq!(
        h.actions.lock().unwrap().as_slice(),
        ["press #3"],
        "approved Confirm must run the pending action"
    );
    assert_ne!(h.owner.session.state, SessionState::Confirming);
    assert!(
        h.owner.backends.hud.poll_confirm().is_none(),
        "HUD poll_confirm must hand the decision out only once"
    );

    // A second poll must not re-run the action.
    h.owner.poll_local().await;
    assert_eq!(h.actions.lock().unwrap().as_slice(), ["press #3"]);
}

#[tokio::test]
async fn confirm_is_dropped_when_element_name_or_role_changed() {
    let mut h = Harness::start();
    h.act("press #3").await;
    assert_eq!(h.owner.session.state, SessionState::Confirming);

    let mut changed = FakeAccessibility {
        actions: h.actions.clone(),
        ..Default::default()
    };
    changed.nodes[2].name = "Save".into();
    changed.nodes[2].role = "edit".into();
    h.owner.backends.accessibility = Box::new(changed);

    h.hud.approve_physical();
    h.owner.poll_local().await;

    assert!(
        h.actions.lock().unwrap().is_empty(),
        "changed #N identity must drop execution"
    );
    assert_ne!(h.owner.session.state, SessionState::Confirming);
}

#[tokio::test]
async fn guest_speaker_is_denied_confirm_required_actions() {
    let mut h = Harness::start();
    h.owner.session.active_speaker = Some(ActiveSpeaker {
        id: "visitor".into(),
        name: "visitor".into(),
        role: SpeakerRole::Guest,
    });
    let body = h.act("press #3").await;
    assert_eq!(body["outcome"], "Denied");
    assert_eq!(body["waiting_confirm"], false);
    assert!(h.actions.lock().unwrap().is_empty());
    assert_ne!(h.owner.session.state, SessionState::Confirming);
}

#[tokio::test]
async fn password_field_element_actions_are_refused() {
    let mut h = Harness::start();
    let resp = h
        .owner
        .handle(IpcRequest::new(
            "pw",
            IpcMethod::Act,
            json!({ "command": "type #2 \"secret\"" }),
        ))
        .await;
    assert!(!resp.ok, "password field actions must fail: {resp:?}");
    let err = resp.error.unwrap_or_default();
    assert!(
        err.to_lowercase().contains("password"),
        "expected password exclusion, got {err}"
    );
    assert!(h.actions.lock().unwrap().is_empty());

    let click = h
        .owner
        .handle(IpcRequest {
            v: 1,
            id: "pw-click".into(),
            method: IpcMethod::Act,
            origin: Some(Origin::LocalUser),
            params: json!({ "command": "click #2" }),
        })
        .await;
    assert!(!click.ok, "{click:?}");
    assert!(h.actions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn new_request_cannot_bypass_pending_confirm() {
    let mut h = Harness::start();
    let held = h.act("press #3").await;
    assert_eq!(held["waiting_confirm"], true);
    assert_eq!(h.owner.session.state, SessionState::Confirming);

    let run = h
        .owner
        .handle(IpcRequest::new(
            "run-enter",
            IpcMethod::Run,
            json!({ "text": "press enter" }),
        ))
        .await;
    assert!(run.ok, "{run:?}");
    assert!(
        h.actions.lock().unwrap().is_empty(),
        "a new request must not run a risky action while Confirm is pending"
    );
    assert_eq!(h.owner.session.state, SessionState::Confirming);
    assert!(h.owner.session.gate.pending_confirm.is_some());

    let second = h.act("press enter").await;
    assert_eq!(second["waiting_confirm"], true);
    assert!(h.actions.lock().unwrap().is_empty());
    assert_eq!(h.owner.session.state, SessionState::Confirming);
}

#[tokio::test]
async fn stop_then_resume_restores_listening() {
    let mut h = Harness::start();
    h.owner
        .handle(IpcRequest::new("listen", IpcMethod::Listen, json!({})))
        .await;
    h.owner.session.cancel.request();
    let stop = h
        .owner
        .handle(IpcRequest::new("stop", IpcMethod::Stop, json!({})))
        .await;
    assert!(stop.ok, "{stop:?}");
    assert_eq!(h.owner.session.state, SessionState::Stopped);

    let resume = h
        .owner
        .handle(IpcRequest::new("resume", IpcMethod::Resume, json!({})))
        .await;
    assert!(resume.ok, "{resume:?}");
    assert_eq!(h.owner.session.state, SessionState::Listening);
    assert!(h.owner.session.voice_active);
    assert!(!h.owner.session.cancel.is_requested());
}

#[tokio::test]
async fn enter_hold_delete_and_unc_open_wait_for_confirm() {
    let mut h = Harness::start();
    for command in [
        "press enter",
        "hold delete",
        r#"open "\\fileserver\share\tool.exe""#,
        "open //fileserver/share/tool.exe",
    ] {
        let body = h.act(command).await;
        assert_eq!(body["waiting_confirm"], true, "{command}: {body:?}");
        assert_eq!(h.owner.session.state, SessionState::Confirming);
        assert!(h.actions.lock().unwrap().is_empty(), "{command}");
        h.owner.session.cancel_confirm();
    }

    let benign = h.act("press tab").await;
    assert_eq!(benign["waiting_confirm"], false);
}

#[tokio::test]
async fn non_physical_confirm_cannot_approve_pending_action() {
    let mut h = Harness::start();
    h.act("press #3").await;
    h.hud.approve_as(Origin::Mcp);
    h.owner.poll_local().await;
    assert!(h.actions.lock().unwrap().is_empty());
}

fn stream_of(lines: &str) -> saiva_brain::BrainStream {
    Box::pin(futures_util::stream::iter(vec![Ok(lines.to_string())]))
}

#[tokio::test]
async fn confirm_all_approve_resumes_planner_for_remaining_goal() {
    let mut h = Harness::start();
    h.owner.session.mode = ExecutionMode::ConfirmAll;
    saiva_brain::run_turn(
        &h.owner.plan,
        &mut h.owner.session,
        &mut h.owner.backends,
        "Click on work profile.",
        Some(stream_of("click #1\ntype \"hello\"\ndone \"typed\"\n")),
    )
    .await
    .unwrap();
    assert_eq!(h.owner.session.state, SessionState::Confirming);
    assert!(h.owner.session.resume_goal_after_confirm);
    assert!(h.actions.lock().unwrap().is_empty());

    h.hud.approve_physical();
    h.owner.poll_local().await;

    assert!(
        h.input
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.contains("click 30 20")),
        "approved first action must run: {:?}",
        h.input.lock().unwrap()
    );
    assert_eq!(
        h.owner.session.state,
        SessionState::Confirming,
        "confirm_all must ask again for the next planned action"
    );
    assert!(h.owner.session.gate.pending_confirm.is_some());

    h.hud.approve_physical();
    h.owner.poll_local().await;
    assert!(
        h.input
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.contains("click 120 80")),
        "second approved action must run after planner continuation: {:?}",
        h.input.lock().unwrap()
    );
}

#[tokio::test]
async fn approved_confirm_resumes_saved_goal_until_done() {
    let mut h = Harness::start();
    saiva_brain::run_turn(
        &h.owner.plan,
        &mut h.owner.session,
        &mut h.owner.backends,
        "press enter then continue",
        Some(stream_of("press enter\ndone \"pressed\"\n")),
    )
    .await
    .unwrap();
    assert_eq!(h.owner.session.state, SessionState::Confirming);
    assert!(h.input.lock().unwrap().is_empty());

    h.hud.approve_physical();
    h.owner.poll_local().await;

    let log = h.input.lock().unwrap().clone();
    assert!(
        log.iter().any(|a| a.contains("press enter")),
        "approved Enter must run: {log:?}"
    );
    assert!(
        log.iter().any(|a| a.contains("click 120 80")),
        "planner must resume the saved goal after Confirm: {log:?}"
    );
    assert_ne!(h.owner.session.state, SessionState::Confirming);
}

#[tokio::test]
async fn confirm_cancel_clears_held_aside_steer() {
    let mut h = Harness::start();
    h.act("press #3").await;
    assert_eq!(h.owner.session.state, SessionState::Confirming);
    let _ = h
        .owner
        .session
        .offer_steer("open chrome instead", saiva_core::SteerSource::Voice);
    assert!(!h.owner.session.steers.is_empty());
    h.hud.deny_physical();
    h.owner.poll_local().await;
    assert_ne!(h.owner.session.state, SessionState::Confirming);
    assert!(h.owner.session.steers.is_empty());
    assert!(h.actions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn confirm_pause_resume_write_audit_entries_with_triggers() {
    let mut h = Harness::start();
    std::env::set_var("SAIVA_AUDIT_LOG", "1");
    h.owner.session.audit = saiva_core::AuditLogger::new(true, h._dir.path().join("audit.jsonl"));

    h.owner
        .handle(IpcRequest::new("pause", IpcMethod::Pause, json!({})))
        .await;
    h.owner
        .handle(IpcRequest::new("resume", IpcMethod::Resume, json!({})))
        .await;
    h.hud.request_stop();
    h.owner.poll_local().await;
    h.owner
        .handle(IpcRequest::new("resume2", IpcMethod::Resume, json!({})))
        .await;
    h.hud.request_toggle();
    h.owner.poll_local().await;
    h.owner
        .handle(IpcRequest::new("resume3", IpcMethod::Resume, json!({})))
        .await;

    h.act("press #3").await;
    h.hud.approve_physical();
    h.owner.poll_local().await;

    h.act("press enter").await;
    h.hud.deny_physical();
    h.owner.poll_local().await;

    let audit = std::fs::read_to_string(h._dir.path().join("audit.jsonl")).unwrap_or_default();
    for needle in [
        "pause trigger=ipc",
        "resume trigger=ipc",
        "pause trigger=hud_stop",
        "pause trigger=pill_toggle",
        "confirm approved trigger=hud_confirm",
        "confirm cancelled trigger=hud_cancel",
    ] {
        assert!(audit.contains(needle), "missing {needle} in {audit}");
    }
}

#[tokio::test]
async fn status_exposes_stt_language_capabilities() {
    let mut h = Harness::start();
    let status = h
        .owner
        .handle(IpcRequest::new("status", IpcMethod::Status, json!({})))
        .await;
    assert!(status.ok, "{status:?}");
    let body = status.result.unwrap();
    assert!(body.get("stt_lang").is_some());
    assert!(body.get("stt_language_selection_supported").is_some());
    assert!(body.get("stt_telugu_supported").is_some());
}
