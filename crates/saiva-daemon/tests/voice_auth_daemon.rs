use saiva_brain::{SpectralSpeakerEmbedder, SpeakerEmbedder, VoiceprintStore};
use saiva_core::{ExecutionMode, SpeakerRole, SAMPLE_RATE_HZ, WINDOW_SAMPLES};
use saiva_daemon::{client_call, run_daemon};
use saiva_protocol::{IpcMethod, IpcRequest};
use serde_json::json;

fn synth_voice(duration_ms: u64, f0_hz: f32, formant_hz: f32, amp: f32) -> Vec<i16> {
    let n = ((SAMPLE_RATE_HZ as u64 * duration_ms) / 1000) as usize;
    let sr = SAMPLE_RATE_HZ as f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let s = 0.55 * (2.0 * std::f32::consts::PI * f0_hz * t).sin()
                + 0.30 * (2.0 * std::f32::consts::PI * (f0_hz * 2.0) * t).sin()
                + 0.15 * (2.0 * std::f32::consts::PI * formant_hz * t).sin();
            (s * amp).clamp(-32767.0, 32767.0) as i16
        })
        .collect()
}

#[tokio::test]
async fn daemon_voice_auth_status_and_ipc_rejection_before_stt() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("voiceprints.dat");

    // Pre-enroll Owner with low-pitch voice A (DPAPI encrypted on Windows).
    let mut embedder = SpectralSpeakerEmbedder::new();
    let owner_sample = synth_voice(1_600, 120.0, 750.0, 8_000.0);
    let emb = embedder.embed(&owner_sample).unwrap();
    let mut store = VoiceprintStore::new();
    store.enroll("Sai", SpeakerRole::Owner, vec![emb]).unwrap();
    store.save(&store_path).unwrap();

    std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
    std::env::set_var("SAIVA_STT", "fixture");
    std::env::set_var("SAIVA_BRAIN", "fake:demo");
    std::env::set_var("SAIVA_VOICE_AUTH", "1");
    std::env::set_var("SAIVA_VOICE_AUTH_BACKEND", "spectral");
    std::env::set_var("SAIVA_VOICE_AUTH_THRESHOLD", "0.80");

    let server = tokio::spawn(async move {
        let _ = run_daemon(ExecutionMode::DryRun).await;
    });

    wait_for_daemon().await;

    // 1. Check /status reports voice_auth enabled, spectral backend, 1 enrolled speaker
    let status = client_call(IpcRequest::new("s1", IpcMethod::Status, json!({})))
        .await
        .unwrap();
    assert!(status.ok);
    let body = status.result.unwrap();
    assert_eq!(body["voice_auth"]["enabled"], true);
    assert_eq!(body["voice_auth"]["backend"], "spectral");
    assert_eq!(body["voice_auth"]["enrolled_count"], 1);

    // 2. Send a short unauthenticated utterance (< 1.2s) -> rejected before STT
    let short_speech = synth_voice(300, 120.0, 750.0, 8_000.0);
    let pause = vec![0i16; WINDOW_SAMPLES * 75];
    let mut combined = short_speech;
    combined.extend_from_slice(&pause);

    let short_resp = client_call(IpcRequest::new(
        "v_short",
        IpcMethod::Voice,
        json!({ "samples": combined }),
    ))
    .await
    .unwrap();
    assert!(short_resp.ok, "{short_resp:?}");
    let short_val = short_resp.result.unwrap();
    assert_eq!(short_val["authorized"], false);
    assert_eq!(short_val["reason"], "too_short_unauthenticated");

    // 3. Send a full Owner utterance (>= 1.2s) -> accepted, transcribed, and recorded in /status
    let mut full_owner = synth_voice(1_500, 121.0, 755.0, 7_800.0);
    full_owner.extend_from_slice(&pause);
    let ok_resp = client_call(IpcRequest::new(
        "v_owner",
        IpcMethod::Voice,
        json!({ "samples": full_owner }),
    ))
    .await
    .unwrap();
    assert!(ok_resp.ok, "{ok_resp:?}");
    let ok_val = ok_resp.result.unwrap();
    assert_eq!(ok_val["authorized"], true);
    assert_eq!(ok_val["speaker"]["name"], "Sai");
    assert_eq!(ok_val["speaker"]["role"], "owner");
    assert_eq!(ok_val["transcript"], "scroll down");

    // 4. Verify /status reflects last_speaker and counts
    let status2 = client_call(IpcRequest::new("s2", IpcMethod::Status, json!({})))
        .await
        .unwrap();
    let va = &status2.result.unwrap()["voice_auth"];
    assert_eq!(va["last_speaker"]["name"], "Sai");
    assert_eq!(va["accepted_count"], 1);
    assert_eq!(va["rejected_count"], 1);

    server.abort();
}

async fn wait_for_daemon() {
    for _ in 0..50 {
        if client_call(IpcRequest::new("wait", IpcMethod::Ping, json!({})))
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("daemon endpoint did not appear");
}
