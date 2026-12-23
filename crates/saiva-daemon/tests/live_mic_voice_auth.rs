use saiva_brain::{SpeakerEmbedder, SpectralSpeakerEmbedder, VoiceprintStore};
use saiva_core::{
    AuditEventType, AuditLogger, ExecutionMode, SpeakerRole, END_PAUSE_WINDOWS, SAMPLE_RATE_HZ,
    WINDOW_SAMPLES,
};
use saiva_daemon::Owner;
use saiva_protocol::{IpcMethod, IpcRequest};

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

/// Speech followed by enough trailing silence for VoiceGate to emit the utterance.
fn live_utterance(speech: Vec<i16>) -> Vec<i16> {
    let mut pcm = speech;
    pcm.extend(vec![0i16; WINDOW_SAMPLES * (END_PAUSE_WINDOWS + 10)]);
    pcm
}

async fn status_voice_auth(owner: &mut Owner) -> serde_json::Value {
    let resp = owner
        .handle(IpcRequest::new(
            "st",
            IpcMethod::Status,
            serde_json::json!({}),
        ))
        .await;
    resp.result.unwrap()["voice_auth"].clone()
}

#[tokio::test]
async fn live_mic_loop_routes_through_voice_auth_and_attributes_audit_speaker() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("voiceprints.dat");
    let audit_path = dir.path().join("audit.jsonl");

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
    std::env::set_var("SAIVA_VOICE_AUTH_THRESHOLD", "0.93");
    std::env::set_var("SAIVA_AUDIT_LOG", "1");

    let mut owner = Owner::start(ExecutionMode::DryRun).expect("owner starts");
    owner.session.listen();

    // 1. Enrolled owner speaks into the live mic path -> accepted before STT.
    let owner_live = live_utterance(synth_voice(1_500, 121.0, 755.0, 7_800.0));
    owner.ingest_captured_pcm(&owner_live).await;

    let va = status_voice_auth(&mut owner).await;
    assert_eq!(va["enabled"], true);
    assert_eq!(
        va["accepted_count"], 1,
        "live mic must update accepted_count: {va}"
    );
    assert_eq!(va["rejected_count"], 0);
    assert_eq!(va["last_speaker"]["name"], "Sai");
    assert_eq!(
        owner.session.speaker_audit_label().as_deref(),
        Some("Sai (owner)")
    );

    let entries = AuditLogger::tail(&audit_path, 50).unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e.speaker.as_deref() == Some("Sai (owner)")),
        "audit.jsonl must attribute the verified live speaker: {entries:?}"
    );

    // 2. A different (unknown) voice -> rejected before STT, audited as policy_block.
    let before_transcript = owner.session.last_transcript.clone();
    let stranger_live = live_utterance(synth_voice(1_500, 1500.0, 5200.0, 8_000.0));
    owner.ingest_captured_pcm(&stranger_live).await;

    let va = status_voice_auth(&mut owner).await;
    assert_eq!(va["accepted_count"], 1);
    assert_eq!(
        va["rejected_count"], 1,
        "live mic must update rejected_count: {va}"
    );
    assert_eq!(owner.session.last_transcript, before_transcript);
    assert!(owner.session.active_speaker.is_none());

    let entries = AuditLogger::tail(&audit_path, 50).unwrap();
    let rejected: Vec<_> = entries
        .iter()
        .filter(|e| {
            e.event_type == AuditEventType::PolicyBlock
                && e.detail
                    .as_deref()
                    .map(|d| d.contains("voice authorization rejected"))
                    .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        rejected.len(),
        1,
        "rejected live voice must be audited: {entries:?}"
    );
    assert!(
        rejected[0].utterance.is_none(),
        "no transcript for rejected audio"
    );
    let rej_detail = rejected[0].detail.as_deref().unwrap_or("");
    assert!(
        rej_detail.contains("reason=below_threshold"),
        "detail={rej_detail}"
    );
    assert!(rej_detail.contains("score="), "detail={rej_detail}");
    assert!(
        rej_detail.contains("threshold=0.930"),
        "detail={rej_detail}"
    );
    assert!(rej_detail.contains("candidate=Sai"), "detail={rej_detail}");
}
