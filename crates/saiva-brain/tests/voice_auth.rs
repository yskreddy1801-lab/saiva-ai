use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use saiva_brain::{
    cosine_similarity, fbank_80, l2_normalize, pcm16_to_wav, read_wav_pcm16, AuthorizedTranscript,
    BrainError, LocalAsr, RejectReason, SpeakerEmbedder, SpectralSpeakerEmbedder, SttBackend,
    VerifiedVia, VoiceAuthConfig, VoiceAuthDecision, VoiceAuthMiddleware, VoicePipeline,
    VoiceprintStore, DEFAULT_VOICE_AUTH_MIN_MS, DEFAULT_VOICE_AUTH_THRESHOLD,
    DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS,
};
use saiva_core::{
    ExecutionMode, FakeDesktop, Session, SpeakerRole, ONSET_WINDOWS, SAMPLE_RATE_HZ,
    SPECULATIVE_PAUSE_WINDOWS, WINDOW_SAMPLES,
};

/// Counting mock STT backend that tracks every single `transcribe()` invocation.
struct CountingAsr {
    calls: Arc<AtomicUsize>,
    transcript: String,
}

impl LocalAsr for CountingAsr {
    fn engine_id(&self) -> &str {
        "counting_mock"
    }

    fn transcribe(&mut self, _pcm16: &[i16]) -> Result<String, BrainError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.transcript.clone())
    }
}

/// Deterministic mock embedder mapping audio peak amplitude bands to orthogonal vectors.
struct BandMockEmbedder;

impl SpeakerEmbedder for BandMockEmbedder {
    fn name(&self) -> &'static str {
        "band_mock"
    }

    fn embed(&mut self, pcm16: &[i16]) -> Result<Vec<f32>, BrainError> {
        let peak = pcm16.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let mut v = if peak < 4_000 {
            vec![1.0, 0.0, 0.0, 0.0] // Speaker A (Owner)
        } else if peak < 10_000 {
            vec![0.0, 1.0, 0.0, 0.0] // Speaker B (Guest)
        } else {
            vec![0.0, 0.0, 1.0, 0.0] // Impostor / background
        };
        l2_normalize(&mut v);
        Ok(v)
    }
}

/// Synthesize a multi-harmonic voice-like PCM16 signal with distinct pitch/formants.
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

fn test_config(store_path: PathBuf) -> VoiceAuthConfig {
    VoiceAuthConfig {
        enabled: true,
        backend: "spectral".into(),
        model_path: PathBuf::from("nonexistent.onnx"),
        store_path,
        threshold: DEFAULT_VOICE_AUTH_THRESHOLD,
        min_utterance_ms: DEFAULT_VOICE_AUTH_MIN_MS,
        trust_window_secs: DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS,
    }
}

#[test]
fn cosine_similarity_and_threshold_accept_reject() {
    let a = vec![1.0, 0.0, 0.0];
    let b = vec![1.0, 0.0, 0.0];
    let c = vec![0.0, 1.0, 0.0];
    assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-6);
    assert!(cosine_similarity(&a, &c).abs() < 1e-6);

    let dir = tempfile::tempdir().unwrap();
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();

    let mut auth = VoiceAuthMiddleware::with_embedder(
        test_config(dir.path().join("vp.dat")),
        store,
        Box::new(BandMockEmbedder),
    );
    let now = Instant::now();

    // Owner signal (peak = 2000 -> [1, 0, 0, 0]), 1.5s
    let owner_pcm = vec![2_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    match auth.verify(&owner_pcm, now) {
        VoiceAuthDecision::Accepted {
            speaker,
            similarity,
            via,
            ..
        } => {
            assert_eq!(speaker.name, "Sai");
            assert_eq!(speaker.role, SpeakerRole::Owner);
            assert!(similarity >= DEFAULT_VOICE_AUTH_THRESHOLD);
            assert_eq!(via, VerifiedVia::Voiceprint);
        }
        other => panic!("expected Accepted, got {other:?}"),
    }

    // Impostor signal (peak = 15000 -> [0, 0, 1, 0]), 1.5s
    let impostor_pcm = vec![15_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    match auth.verify(&impostor_pcm, now + Duration::from_secs(1)) {
        VoiceAuthDecision::Rejected {
            reason,
            best_similarity,
            ..
        } => {
            assert_eq!(reason, RejectReason::BelowThreshold);
            assert!(best_similarity.unwrap() < DEFAULT_VOICE_AUTH_THRESHOLD);
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[test]
fn spectral_embedder_distinguishes_voices_and_fbank_shapes() {
    let voice_a1 = synth_voice(1500, 120.0, 750.0, 8000.0);
    let voice_a2 = synth_voice(1600, 122.0, 760.0, 7500.0);
    let voice_b = synth_voice(1500, 290.0, 2400.0, 8000.0);

    let (fb, frames) = fbank_80(&voice_a1);
    assert_eq!(fb.len(), frames * 80);
    assert!(frames >= 100);

    let mut embedder = SpectralSpeakerEmbedder::new();
    let ea1 = embedder.embed(&voice_a1).unwrap();
    let ea2 = embedder.embed(&voice_a2).unwrap();
    let eb = embedder.embed(&voice_b).unwrap();

    assert_eq!(ea1.len(), SpectralSpeakerEmbedder::DIM);
    let same_sim = cosine_similarity(&ea1, &ea2);
    let diff_sim = cosine_similarity(&ea1, &eb);
    assert!(
        same_sim > diff_sim,
        "expected same voice ({same_sim}) > different voice ({diff_sim})"
    );
    assert!(
        same_sim > 0.85,
        "expected high same-speaker similarity: {same_sim}"
    );
}

#[test]
fn sliding_trust_window_for_short_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();

    let mut cfg = test_config(dir.path().join("vp.dat"));
    cfg.min_utterance_ms = 1_200;
    cfg.trust_window_secs = 20;

    let mut auth = VoiceAuthMiddleware::with_embedder(cfg, store, Box::new(BandMockEmbedder));
    let t0 = Instant::now();

    // 1. Short command (500ms < 1200ms) with NO prior verified session -> REJECTED
    let short_pcm = vec![2_000i16; (SAMPLE_RATE_HZ as usize) / 2];
    match auth.verify(&short_pcm, t0) {
        VoiceAuthDecision::Rejected { reason, .. } => {
            assert_eq!(reason, RejectReason::TooShortUnauthenticated);
        }
        other => panic!("expected TooShortUnauthenticated, got {other:?}"),
    }

    // 2. Full utterance (1500ms) from Owner -> ACCEPTED via Voiceprint
    let full_pcm = vec![2_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    assert!(auth
        .verify(&full_pcm, t0 + Duration::from_secs(1))
        .is_accepted());

    // 3. Short command ("stop", 500ms) 10s later (inside 20s trust window) -> ACCEPTED via TrustWindow
    match auth.verify(&short_pcm, t0 + Duration::from_secs(11)) {
        VoiceAuthDecision::Accepted { speaker, via, .. } => {
            assert_eq!(speaker.name, "Sai");
            assert_eq!(via, VerifiedVia::TrustWindow);
        }
        other => panic!("expected TrustWindow acceptance, got {other:?}"),
    }

    // 4. Short command 25s after last full verification (expired) -> REJECTED
    match auth.verify(&short_pcm, t0 + Duration::from_secs(26)) {
        VoiceAuthDecision::Rejected { reason, .. } => {
            assert_eq!(reason, RejectReason::TooShortUnauthenticated);
        }
        other => panic!("expected expired trust window rejection, got {other:?}"),
    }
}

#[test]
fn voiceprint_store_dpapi_roundtrip_and_crud() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("voiceprints.dat");

    let mut store = VoiceprintStore::new();
    let p1 = store
        .enroll(
            "Sai",
            SpeakerRole::Owner,
            vec![vec![1.0, 0.0, 0.0, 0.0], vec![0.98, 0.2, 0.0, 0.0]],
        )
        .unwrap();
    let p2 = store
        .enroll(
            "GuestUser",
            SpeakerRole::Guest,
            vec![vec![0.0, 1.0, 0.0, 0.0]],
        )
        .unwrap();
    assert_eq!(store.len(), 2);
    assert_eq!(p1.role, SpeakerRole::Owner);
    assert_eq!(p2.role, SpeakerRole::Guest);

    store.save(&store_path).unwrap();

    // Verify encrypted at rest on Windows (magic header SVVP1\x01, no plaintext speaker names)
    #[cfg(windows)]
    {
        let raw = std::fs::read(&store_path).unwrap();
        assert_eq!(&raw[..6], b"SVVP1\x01");
        let raw_lossy = String::from_utf8_lossy(&raw);
        assert!(
            !raw_lossy.contains("GuestUser"),
            "voiceprint store must be DPAPI-encrypted on Windows, not plaintext"
        );
    }

    // Round-trip load
    let mut loaded = VoiceprintStore::load(&store_path).unwrap();
    assert_eq!(loaded.len(), 2);
    let (matched, score) = loaded.match_embedding(&[1.0, 0.0, 0.0, 0.0]).unwrap();
    assert_eq!(matched.name, "Sai");
    assert!(score > 0.99);

    // Removal
    assert!(loaded.remove("GuestUser"));
    assert!(!loaded.remove("NonExistent"));
    assert_eq!(loaded.len(), 1);
    loaded.save(&store_path).unwrap();

    let reloaded = VoiceprintStore::load(&store_path).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded.profiles()[0].name, "Sai");
}

#[tokio::test]
async fn pipeline_gate_rejects_unauthorized_audio_before_stt_is_called() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();

    let auth = VoiceAuthMiddleware::with_embedder(
        test_config(dir.path().join("vp.dat")),
        store,
        Box::new(BandMockEmbedder),
    );

    let stt_calls = Arc::new(AtomicUsize::new(0));
    let mut pipeline = VoicePipeline::free_default();
    pipeline.stt = SttBackend::Local(Box::new(CountingAsr {
        calls: Arc::clone(&stt_calls),
        transcript: "open notepad".into(),
    }));
    pipeline.set_voice_auth(Some(auth));

    // Also verify speculative STT is skipped when voice_auth is enabled.
    let mut session = Session::new(ExecutionMode::DryRun);
    let mut backends = FakeDesktop::default().into_backends();
    let onset = saiva_core::tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 2), 6_000);
    let spec_pause = vec![0i16; WINDOW_SAMPLES * (SPECULATIVE_PAUSE_WINDOWS + 2)];
    pipeline
        .push_pcm(&onset, &mut session, &mut backends)
        .unwrap();
    let spec_push = pipeline
        .push_pcm(&spec_pause, &mut session, &mut backends)
        .unwrap();
    assert!(spec_push.speculative.is_none());
    assert_eq!(
        stt_calls.load(Ordering::SeqCst),
        0,
        "speculative STT must NOT be invoked while voice_auth is active"
    );

    // Unauthorized speaker (peak = 15000 -> impostor): STT MUST NOT be called!
    let impostor_pcm = vec![15_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    let res = pipeline
        .transcribe_authorized_utterance(&impostor_pcm)
        .await
        .unwrap();
    assert!(matches!(res, AuthorizedTranscript::Rejected(_)));
    assert_eq!(
        stt_calls.load(Ordering::SeqCst),
        0,
        "STT must NOT be called for rejected speaker"
    );

    // Authorized speaker (peak = 2000 -> Owner): STT IS called exactly once!
    let owner_pcm = vec![2_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    let res = pipeline
        .transcribe_authorized_utterance(&owner_pcm)
        .await
        .unwrap();
    match res {
        AuthorizedTranscript::Authorized { text, speaker, .. } => {
            assert_eq!(text, "open notepad");
            assert_eq!(speaker.unwrap().name, "Sai");
        }
        other => panic!("expected Authorized, got {other:?}"),
    }
    assert_eq!(stt_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn wav_pcm16_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let wav_path = dir.path().join("sample.wav");
    let pcm = synth_voice(500, 180.0, 1200.0, 6000.0);
    let wav_bytes = pcm16_to_wav(&pcm, SAMPLE_RATE_HZ);
    std::fs::write(&wav_path, wav_bytes).unwrap();

    let decoded = read_wav_pcm16(&wav_path).unwrap();
    assert_eq!(decoded, pcm);
}

#[test]
fn missing_onnx_model_fails_closed_without_crashing() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("vp.dat");
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();
    store.save(&store_path).unwrap();

    let cfg = VoiceAuthConfig {
        enabled: true,
        backend: "onnx".into(),
        model_path: dir.path().join("does_not_exist.onnx"),
        store_path: store_path.clone(),
        threshold: DEFAULT_VOICE_AUTH_THRESHOLD,
        min_utterance_ms: DEFAULT_VOICE_AUTH_MIN_MS,
        trust_window_secs: DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS,
    };
    let err = saiva_brain::build_embedder(&cfg).err().unwrap();
    let msg = err.to_string();
    assert!(
        msg.contains("SAIVA_VOICE_AUTH_MODEL") && msg.contains("SAIVA_VOICE_AUTH_BACKEND=spectral"),
        "expected actionable error message, got: {msg}"
    );
}

#[test]
fn trust_window_never_bypasses_full_impostor_and_invalidates_on_reject() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("vp.dat");
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();
    store.save(&store_path).unwrap();

    let cfg = test_config(store_path);
    let mut auth = VoiceAuthMiddleware::with_embedder(cfg, store, Box::new(BandMockEmbedder));
    let t0 = Instant::now();

    // 1. Full owner utterance establishes trust window.
    let owner_full = vec![2_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    assert!(auth.verify(&owner_full, t0).is_accepted());

    // 2. Full-length impostor utterance 2s later MUST be rejected (never bypassed by trust window).
    let impostor_full = vec![12_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    match auth.verify(&impostor_full, t0 + Duration::from_secs(2)) {
        VoiceAuthDecision::Rejected { reason, .. } => {
            assert_eq!(reason, RejectReason::BelowThreshold);
        }
        other => panic!("full impostor utterance must be rejected, got {other:?}"),
    }

    // 3. Trust window must now be invalidated: a short (< min_ms) follow-up is rejected.
    let short_followup = vec![2_000i16; (SAMPLE_RATE_HZ as usize) / 4];
    match auth.verify(&short_followup, t0 + Duration::from_secs(3)) {
        VoiceAuthDecision::Rejected { reason, .. } => {
            assert_eq!(reason, RejectReason::TooShortUnauthenticated);
        }
        other => panic!("short utterance after rejection must not use trust window, got {other:?}"),
    }
}

#[test]
fn incompatible_legacy_voiceprint_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("vp.dat");
    // Simulate a legacy 64-dim spectral v1 voiceprint stored on disk.
    let mut store = VoiceprintStore::new();
    let mut legacy = vec![0.0f32; 64];
    legacy[0] = -0.98;
    legacy[1] = -0.04;
    store
        .enroll("Sai", SpeakerRole::Owner, vec![legacy])
        .unwrap();
    store.save(&store_path).unwrap();

    let cfg = test_config(store_path);
    let mut auth =
        VoiceAuthMiddleware::with_embedder(cfg, store, Box::new(SpectralSpeakerEmbedder::new()));
    let speech = synth_voice(1_500, 140.0, 900.0, 8_000.0);
    match auth.verify(&speech, Instant::now()) {
        VoiceAuthDecision::Rejected { reason, detail, .. } => {
            assert_eq!(reason, RejectReason::IncompatibleVoiceprint);
            assert!(
                detail.contains("re-enroll"),
                "expected re-enroll hint: {detail}"
            );
        }
        other => panic!("legacy 64-dim voiceprint must fail closed, got {other:?}"),
    }
}

#[test]
fn spectral_v2_is_68_dim_and_not_c0_dominated() {
    let mut emb = SpectralSpeakerEmbedder::new();
    let low_voice = synth_voice(1_500, 115.0, 720.0, 8_000.0);
    let high_voice = synth_voice(1_500, 290.0, 2_600.0, 8_000.0);
    let v1 = emb.embed(&low_voice).unwrap();
    let v2 = emb.embed(&high_voice).unwrap();
    assert_eq!(v1.len(), SpectralSpeakerEmbedder::DIM);
    assert_eq!(v1.len(), 68);
    assert!(
        v1[0].abs() < 0.85,
        "dim 0 must not dominate norm: {}",
        v1[0]
    );
    let cross = saiva_brain::cosine_similarity(&v1, &v2);
    assert!(
        cross < 0.70,
        "distinct synthetic voices must separate cleanly, got {cross:.4}"
    );
}

#[test]
fn onnx_default_threshold_is_calibrated_and_env_override_wins() {
    assert!(
        (DEFAULT_VOICE_AUTH_THRESHOLD - 0.27).abs() < 1e-6,
        "ONNX default threshold should be 0.27, got {DEFAULT_VOICE_AUTH_THRESHOLD}"
    );
    // Short quiet owner attempts scored 0.292-0.483; TTS impostors <= 0.222
    // (short cuts) after the noise enrollment sample is ignored.
    let owner_near_miss = 0.292f32;
    let impostor_max = 0.222f32;
    assert!(owner_near_miss > DEFAULT_VOICE_AUTH_THRESHOLD);
    assert!(impostor_max < DEFAULT_VOICE_AUTH_THRESHOLD);
    assert!(DEFAULT_VOICE_AUTH_THRESHOLD - impostor_max >= 0.04);
}

#[test]
fn outlier_enrollment_sample_is_ignored_when_matching() {
    let mut store = VoiceprintStore::new();
    let outlier = vec![0.0f32, 0.0, 1.0];
    let a = vec![1.0f32, 0.0, 0.0];
    let b = vec![0.97f32, 0.2, 0.0];
    store
        .enroll_with_meta(
            "Sai",
            SpeakerRole::Owner,
            vec![outlier.clone(), a.clone(), b],
            Some("onnx"),
            Some(1),
        )
        .unwrap();
    // Owner probe close to samples 1 and 2.
    let probe = vec![0.99f32, 0.1, 0.0];
    let (_, score) = store.match_embedding(&probe).unwrap();
    assert!(score > 0.95, "owner score {score}");
    // A probe resembling only the outlier sample must not be boosted by it.
    let (_, outlier_score) = store.match_embedding(&outlier).unwrap();
    assert!(
        outlier_score < 0.30,
        "outlier sample must not be used for matching, got {outlier_score}"
    );
}

/// Mock embedder returning a fixed direction per peak band, for middleware tests.
#[test]
fn verify_trims_silence_padding_before_embedding() {
    // Padded clip: 1 s silence + 1.5 s speech + 1 s silence. The mock embedder
    // keys on peak, so identity is unchanged, but trimming must keep speech.
    let mut clip = vec![0i16; 16_000];
    clip.extend(synth_voice(1500, 120.0, 750.0, 2000.0));
    clip.extend(vec![0i16; 16_000]);
    let trimmed = saiva_brain::trim_silence(&clip);
    assert!(trimmed.len() < clip.len());
    assert!(trimmed.len() >= 16_000 * 3 / 2);
    let peak = trimmed.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(
        peak < 4_000 && peak > 1_000,
        "speech preserved, peak {peak}"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();
    let mut auth = VoiceAuthMiddleware::with_embedder(
        test_config(dir.path().join("vp.dat")),
        store,
        Box::new(BandMockEmbedder),
    );
    assert!(auth.verify(&clip, Instant::now()).is_accepted());
}

#[test]
fn long_utterance_windowed_embedding_stays_near_short_enrollment() {
    let enroll = synth_voice(1600, 120.0, 750.0, 8000.0);
    let mut long = Vec::new();
    for i in 0..5 {
        long.extend(synth_voice(1400, 120.0 + i as f32 * 0.4, 750.0, 7800.0));
        long.extend(vec![0i16; 6_000]);
    }
    let mut embedder = SpectralSpeakerEmbedder::new();
    let enrolled = saiva_brain::embed_speaker_utterance(&mut embedder, &enroll).unwrap();
    let probe = saiva_brain::embed_speaker_utterance(&mut embedder, &long).unwrap();
    let sim = cosine_similarity(&enrolled, &probe);
    assert!(
        sim > 0.80,
        "windowed long utterance should stay close to enrollment, got {sim}"
    );
    assert!((DEFAULT_VOICE_AUTH_THRESHOLD - 0.27).abs() < 1e-6);
    let prepared = saiva_brain::prepare_speaker_pcm(&long);
    let windows = saiva_brain::speaker_embed_windows(&prepared);
    assert!(windows.len() >= 2, "long clip should be windowed");
}

#[test]
fn score_report_does_not_change_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VoiceprintStore::new();
    let mut embedder = SpectralSpeakerEmbedder::new();
    let sample = synth_voice(1600, 121.0, 755.0, 8000.0);
    let emb = saiva_brain::embed_speaker_utterance(&mut embedder, &sample).unwrap();
    store
        .enroll_with_meta(
            "Sai",
            SpeakerRole::Owner,
            vec![emb],
            Some("spectral"),
            Some(2),
        )
        .unwrap();
    let report = saiva_brain::score_against_store(
        &mut embedder,
        &store,
        &sample,
        DEFAULT_VOICE_AUTH_THRESHOLD,
    )
    .unwrap();
    assert_eq!(report.threshold, DEFAULT_VOICE_AUTH_THRESHOLD);
    assert!(report.best_similarity.unwrap() > 0.9);
    let _ = dir;
}

const DUMP_CHILD_ENV: &str = "SAIVA_TEST_REJECT_DUMP_CHILD";

/// Runs the dump check in a separate child process so the process-wide
/// SAIVA_RUNTIME_DIR / SAIVA_DEBUG_FRAMES variables never affect tests running
/// in parallel in this process.
#[test]
fn rejected_audio_is_dumped_when_debug_frames_enabled() {
    if std::env::var(DUMP_CHILD_ENV).is_ok() {
        rejected_dump_child_body();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "rejected_audio_is_dumped_when_debug_frames_enabled",
            "--nocapture",
        ])
        .env(DUMP_CHILD_ENV, "1")
        .env("SAIVA_RUNTIME_DIR", dir.path())
        .env("SAIVA_DEBUG_FRAMES", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child dump test failed:
{}
{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let wav = dir.path().join("debug").join("last_rejected_audio.wav");
    let txt = dir.path().join("debug").join("last_rejected_audio.txt");
    assert!(wav.exists(), "rejected wav should be written");
    let meta = std::fs::read_to_string(&txt).unwrap();
    assert!(meta.contains("reason=below_threshold"), "{meta}");
    assert!(meta.contains("score="), "{meta}");
    assert!(meta.contains("duration_ms=1500"), "{meta}");
}

fn rejected_dump_child_body() {
    let mut store = VoiceprintStore::new();
    store
        .enroll("Sai", SpeakerRole::Owner, vec![vec![1.0, 0.0, 0.0, 0.0]])
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut auth = VoiceAuthMiddleware::with_embedder(
        test_config(dir.path().join("vp.dat")),
        store,
        Box::new(BandMockEmbedder),
    );
    let impostor = vec![15_000i16; (SAMPLE_RATE_HZ as usize * 3) / 2];
    let decision = auth.verify(&impostor, Instant::now());
    assert!(!decision.is_accepted());
}

#[test]
fn mixed_language_enrollment_samples_still_match_owner() {
    // English (e0, e1) and Telugu (t) phrases of the same speaker. Cross-lingual
    // same-speaker cosine can be ~0.35-0.55, which the old 0.40 cutoff could drop.
    let e0 = vec![1.0f32, 0.0, 0.0, 0.0];
    let e1 = vec![0.63f32, 0.7765, 0.0, 0.0];
    let t = vec![0.38f32, 0.10, 0.9196, 0.0];
    let mut store = VoiceprintStore::new();
    store
        .enroll_with_meta(
            "Sai",
            SpeakerRole::Owner,
            vec![e0, e1, t.clone()],
            Some("onnx"),
            Some(1),
        )
        .unwrap();
    // A Telugu probe close to the Telugu enrollment sample must match through it.
    let probe_te = vec![0.40f32, 0.08, 0.91, 0.05];
    let (_, score_te) = store.match_embedding(&probe_te).unwrap();
    assert!(
        score_te >= DEFAULT_VOICE_AUTH_THRESHOLD,
        "Telugu owner probe should match the Telugu enrollment sample, got {score_te}"
    );
    let impostor = vec![0.0f32, 0.0, 0.1, 0.995];
    let (_, score_imp) = store.match_embedding(&impostor).unwrap();
    assert!(
        score_imp < DEFAULT_VOICE_AUTH_THRESHOLD,
        "impostor {score_imp}"
    );
}

#[test]
fn short_quiet_owner_scores_pass_default_threshold_and_tts_does_not() {
    // Scores measured on 21 Dec against the enrolled profile (noise sample ignored).
    let owner_rejected = [0.472f32, 0.360, 0.453, 0.410, 0.292, 0.483, 0.324, 0.435];
    for s in owner_rejected {
        assert!(
            s >= DEFAULT_VOICE_AUTH_THRESHOLD,
            "owner attempt {s} rejected"
        );
    }
    let tts = [0.180f32, 0.055, 0.115, -0.019, -0.056, -0.071, 0.222];
    for s in tts {
        assert!(
            s < DEFAULT_VOICE_AUTH_THRESHOLD,
            "TTS impostor {s} accepted"
        );
    }
    // The 0.069 rejection had almost no similarity and stays rejected.
    const {
        assert!(0.069f32 < DEFAULT_VOICE_AUTH_THRESHOLD);
    }
}
