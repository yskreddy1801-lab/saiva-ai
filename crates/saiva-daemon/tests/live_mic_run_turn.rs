use std::sync::OnceLock;

use tokio::sync::Mutex;

use saiva_core::{ExecutionMode, SessionState, END_PAUSE_WINDOWS, SAMPLE_RATE_HZ, WINDOW_SAMPLES};
use saiva_daemon::Owner;
use saiva_protocol::{IpcMethod, IpcRequest};
use serde_json::json;

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn tone(duration_ms: u64) -> Vec<i16> {
    let n = ((SAMPLE_RATE_HZ as u64 * duration_ms) / 1000) as usize;
    let sr = SAMPLE_RATE_HZ as f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            ((t * 440.0 * std::f32::consts::TAU).sin() * 8_000.0) as i16
        })
        .collect()
}

fn live_utterance() -> Vec<i16> {
    let mut pcm = tone(400);
    pcm.extend(vec![0i16; WINDOW_SAMPLES * (END_PAUSE_WINDOWS + 10)]);
    pcm
}

fn start_owner(dir: &tempfile::TempDir) -> Owner {
    std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
    std::env::remove_var("SAIVA_VOICE_AUTH");
    std::env::set_var("SAIVA_STT", "fixture");
    std::env::set_var("SAIVA_BRAIN", "fake:demo");
    std::fs::write(dir.path().join("onboarding.done"), b"1").unwrap();
    let mut owner = Owner::start(ExecutionMode::DryRun).expect("owner starts");
    owner.session.listen();
    owner
}

#[tokio::test]
async fn live_mic_utterance_runs_turn_and_sets_last_command() {
    let _guard = env_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut owner = start_owner(&dir);

    owner.ingest_captured_pcm(&live_utterance()).await;

    assert_eq!(
        owner.session.last_transcript.as_deref(),
        Some("scroll down"),
        "fixture STT must transcribe the finished utterance"
    );
    assert!(
        owner.session.last_command.is_some(),
        "finished mic utterance must invoke run_turn and update last_command, got {:?}",
        owner.session.last_command
    );
    assert!(
        !owner.session.turn_in_flight,
        "turn_in_flight must clear after the utterance turn"
    );
    assert!(
        owner.session.steers.is_empty(),
        "a finished utterance must not be dropped into the steer queue"
    );

    // A second finished utterance must also run, not inherit leftover Thinking/task_goal.
    owner.session.last_command = None;
    owner.ingest_captured_pcm(&live_utterance()).await;
    assert!(
        owner.session.last_command.is_some(),
        "second mic utterance must also execute a turn"
    );
}

#[tokio::test]
async fn ipc_voice_utterance_runs_turn_after_thinking_transition() {
    let _guard = env_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut owner = start_owner(&dir);
    let samples = live_utterance();
    let resp = owner
        .handle(IpcRequest::new(
            "voice",
            IpcMethod::Voice,
            json!({ "samples": samples }),
        ))
        .await;
    assert!(resp.ok, "{resp:?}");
    assert!(
        owner.session.last_command.is_some(),
        "IPC voice path must run_turn after voice.rs sets Thinking"
    );
}

#[tokio::test]
async fn steer_during_in_flight_turn_queues_and_confirm_stays_pending() {
    let _guard = env_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut owner = start_owner(&dir);

    owner.session.state = SessionState::Acting;
    owner.session.turn_in_flight = true;
    owner.session.task_goal = Some("open notepad".into());
    let resp = owner
        .handle(IpcRequest::new(
            "run",
            IpcMethod::Run,
            json!({ "text": "no, the other tab" }),
        ))
        .await;
    assert!(resp.ok, "{resp:?}");
    assert_eq!(owner.session.steers.len(), 1);
    assert!(owner.session.last_command.is_none());

    owner.session.state = SessionState::Confirming;
    owner.session.turn_in_flight = false;
    owner.session.gate.pending_confirm = Some("press enter".into());
    owner.session.pending_command = Some(saiva_protocol::Command::Press {
        keys: vec!["enter".into()],
    });
    let resp = owner
        .handle(IpcRequest::new(
            "run",
            IpcMethod::Run,
            json!({ "text": "never mind, click cancel" }),
        ))
        .await;
    assert!(resp.ok, "{resp:?}");
    assert_eq!(owner.session.state, SessionState::Confirming);
    assert_eq!(
        owner.session.gate.pending_confirm.as_deref(),
        Some("press enter")
    );
    assert!(owner.session.pending_command.is_some());
}
