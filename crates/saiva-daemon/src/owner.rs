use saiva_brain::{
    default_model_dir, run_turn, stt_language_warning, stt_supports_language_selection,
    stt_supports_telugu, AppConfig, AuthorizedTranscript, RoutePlan, VoiceAuthMiddleware,
    VoicePipeline, VoiceprintStore,
};
use saiva_core::{
    execute_command, execute_confirmed, format_persistent_context, load_memory, memory_path,
    ActionFx, AppPolicyEngine, AuditEntry, AuditEventType, AuditLogger, AuditOutcome,
    DesktopBackends, DesktopClaim, ExecutionMode, GestureConfig, HudPill, PartialAction, Session,
    SessionState, SpeculativeTurn, SteerSource, TakeoverAction, WakeDecision, WakePhraseGate,
    ONBOARDING_PROMPT,
};
use saiva_protocol::{Command, IpcMethod, IpcRequest, IpcResponse, Origin, ParseOutcome};
use saiva_windows::desktop_backends;
use serde_json::json;

use crate::error::DaemonError;
use crate::paths::{lock_path, runtime_dir, voiceprint_store_path};

pub struct Owner {
    pub session: Session,
    pub backends: DesktopBackends,
    pub plan: RoutePlan,
    pub voice: VoicePipeline,
    pub stt_language: Option<String>,
    /// Mic audio captured before this instant is treated as TTS echo / action
    /// noise and discarded instead of being fed to VoiceGate.
    mic_gate_until: Option<std::time::Instant>,
    wake_gate: WakePhraseGate,
    wake_enabled: bool,
    speculative: SpeculativeTurn,
    _claim: DesktopClaim,
}

impl Owner {
    pub fn start(mode: ExecutionMode) -> Result<Self, DaemonError> {
        Self::start_with_backends(mode, desktop_backends())
    }

    /// Start the owner with explicit desktop backends. Tests inject fakes so
    /// Confirm / HUD flows can run without a live Windows desktop.
    pub fn start_with_backends(
        mode: ExecutionMode,
        backends: DesktopBackends,
    ) -> Result<Self, DaemonError> {
        std::fs::create_dir_all(runtime_dir())?;
        let claim = DesktopClaim::acquire(lock_path())?;
        let cfg = AppConfig::load_effective();
        let stt_language = cfg.voice.stt_language.clone();
        let plan = RoutePlan::from_config(&cfg)?;
        let mut voice = if std::env::var("SAIVA_STT").ok().as_deref() == Some("fixture") {
            VoicePipeline::free_default()
        } else {
            VoicePipeline::from_config(&cfg.voice, &default_model_dir()).map_err(|err| {
                DaemonError::Config(format!(
                    "speech setup failed: {err}. Download the local model with `saiva models download parakeet:v3`, or set SAIVA_STT=fixture only for tests."
                ))
            })?
        };
        let rt_dir = runtime_dir();
        let policy = AppPolicyEngine::from_env(&rt_dir);
        let audit = AuditLogger::from_env(&rt_dir);
        let mut session = Session::with_runtime_controls(mode, policy, audit);
        session.gesture_config = GestureConfig::from_env();
        session.custom_instructions = cfg.custom_instructions.clone();
        session.memory_enabled = cfg.memory.enabled;
        if cfg.memory.enabled {
            let path = memory_path(&rt_dir);
            let file = load_memory(&path);
            let persisted = format_persistent_context(&file);
            if !persisted.is_empty() {
                for turn in file.turns {
                    session.record_turn(turn);
                }
            }
        }
        let mut backends = backends;
        backends.input.set_work_cancel(session.cancel.clone());
        backends.hud.set_work_cancel(session.cancel.clone());
        voice.cancel = session.cancel.clone();
        let store_path = voiceprint_store_path();
        if let Some(auth) = VoiceAuthMiddleware::from_env(&store_path, &default_model_dir()) {
            voice.set_voice_auth(Some(auth));
        }
        let mut owner = Self {
            session,
            backends,
            plan,
            voice,
            stt_language,
            mic_gate_until: None,
            wake_gate: WakePhraseGate::new(
                &cfg.wake_phrase(),
                saiva_core::DEFAULT_WAKE_COOLDOWN_MS,
            ),
            wake_enabled: cfg.voice.wake_word,
            speculative: SpeculativeTurn::default(),
            _claim: claim,
        };
        if let Some(warn) =
            stt_language_warning(&owner.plan.speech.spec, owner.stt_language.as_deref())
        {
            tracing::warn!("{warn}");
        }
        owner.sync_hud();
        if !onboarding_done() {
            owner.begin_voice_onboarding();
        } else if !fixture_audio() && mode != ExecutionMode::DryRun {
            let cfg = AppConfig::load_effective();
            if cfg.voice.wake_word {
                tracing::info!(
                    "wake-word phrase mode is on (local VAD+STT). Dedicated KWS model ready: {}. Idle CPU is higher than with wake_word off.",
                    AppConfig::wake_word_kws_model_ready()
                );
                owner.session.listen();
                owner.session.wake_waiting = true;
                owner.wake_gate.arm();
            } else {
                // Skydive-style hands-free startup: enter continuous Listening immediately.
                owner.session.listen();
            }
            owner.sync_hud();
        }
        // Fixture STT is the deterministic test/demo path: injected IPC voice PCM
        // drives VoiceGate, so the live microphone must not feed the same gate.
        if !fixture_audio() {
            let _ = owner.backends.audio.start_listen();
        }
        Ok(owner)
    }

    fn begin_voice_onboarding(&mut self) {
        self.session.begin_onboarding();
        let _ = self.backends.hud.show_status(ONBOARDING_PROMPT);
        let _ = self.backends.speech.speak(ONBOARDING_PROMPT);
        self.sync_hud();
    }

    fn sync_hud(&mut self) {
        let _ = self.backends.hud.show_pill(self.session.hud_pill());
    }

    fn audit_control(&mut self, event_type: AuditEventType, outcome: AuditOutcome, detail: &str) {
        if !self.session.audit.is_enabled() {
            return;
        }
        let (active_app, active_title) = self.backends.accessibility.foreground_window();
        let _ = self.session.audit.record(AuditEntry::sanitized(
            event_type,
            active_app,
            active_title,
            self.session.speaker_audit_label(),
            None,
            None,
            saiva_core::PolicyDecisionKind::Allow,
            outcome,
            Some(detail),
        ));
    }

    pub fn pill(&self) -> HudPill {
        self.session.hud_pill()
    }

    pub async fn handle(&mut self, req: IpcRequest) -> IpcResponse {
        let origin = req.origin.unwrap_or(Origin::LocalUser);
        match req.method {
            IpcMethod::Ping => IpcResponse::ok(req.id, json!({"pong": true})),
            IpcMethod::Status => IpcResponse::ok(
                req.id,
                json!({
                    "session": self.session.status(),
                    "pill": self.pill().label(),
                    "speech": self.plan.speech.spec,
                    "brain": self.plan.brain.spec,
                    "stt": self.plan.speech.spec,
                    "stt_lang": self.stt_language.as_deref().unwrap_or("auto"),
                    "stt_language_selection_supported": stt_supports_language_selection(&self.plan.speech.spec),
                    "stt_telugu_supported": stt_supports_telugu(&self.plan.speech.spec),
                    "memlayer": {
                        "enabled": self.plan.memlayer.is_some(),
                        "url": self.plan.memlayer.as_ref().map(|m| m.base_url()),
                    },
                    "voice_active": self.session.voice_active,
                    "local_only": self.voice.policy.local_only,
                    "onboarding": self.session.onboarding,
                    "visual_controls": self.session.gesture_config.visual_controls,
                    "gestures": self.session.gesture_config.gestures,
                    "mouse_speed": self.session.gesture_config.mouse_speed.as_str(),
                    "park_pointer": self.session.gesture_config.park_pointer,
                    "hotkey": self.session.gesture_config.hotkey,
                    "wake_word": self.wake_enabled,
                    "wake_word_supported": AppConfig::wake_word_supported(),
                    "wake_word_kws_model_ready": AppConfig::wake_word_kws_model_ready(),
                    "wake_phrase": self.wake_gate.phrase(),
                    "memory_enabled": self.session.memory_enabled,
                    "custom_instructions_set": !self.session.custom_instructions.is_empty(),
                    "voice_auth": self.voice.voice_auth_status(
                        VoiceprintStore::load(&voiceprint_store_path())
                            .map(|s| s.len())
                            .unwrap_or(0),
                    ),
                    "app_policy": self.session.policy.summary(),
                    "audit_log": self.session.audit.status(),
                }),
            ),
            IpcMethod::Listen => {
                self.session.cancel.clear();
                self.session.listen();
                let _ = self.backends.audio.start_listen();
                self.sync_hud();
                IpcResponse::ok(
                    req.id,
                    json!({
                        "pill": self.pill().label(),
                        "state": self.session.status(),
                    }),
                )
            }
            IpcMethod::Voice => self.ingest_voice(req.id, &req.params).await,
            IpcMethod::Stop => {
                self.session.stop();
                let _ = self.backends.input.release_held();
                let _ = self.backends.hud.clear_guide();
                let _ = self.backends.hud.clear_target_cue();
                if self.session.gesture_config.visual_controls {
                    let _ = self.backends.hud.show_action_fx(&ActionFx::Clear);
                }
                let _ = self.backends.audio.interrupt_playback();
                let _ = self.backends.audio.stop_listen();
                let _ = self.backends.speech.interrupt();
                self.sync_hud();
                IpcResponse::ok(req.id, json!({"stopped": true}))
            }
            IpcMethod::Pause => {
                self.session.pause();
                self.audit_control(AuditEventType::Turn, AuditOutcome::Ok, "pause trigger=ipc");
                let _ = self.backends.speech.interrupt();
                let _ = self.backends.audio.interrupt_playback();
                self.sync_hud();
                IpcResponse::ok(
                    req.id,
                    json!({
                        "pill": self.pill().label(),
                        "state": self.session.status(),
                    }),
                )
            }
            IpcMethod::Resume => {
                self.session.cancel.clear();
                self.session.resume();
                self.audit_control(AuditEventType::Turn, AuditOutcome::Ok, "resume trigger=ipc");
                if let Some(prompt) = self.session.take_resume_prompt() {
                    if self.session.state == SessionState::Confirming {
                        // Resume never approves a pending Confirm card.
                    } else {
                        let _ = run_turn(
                            &self.plan,
                            &mut self.session,
                            &mut self.backends,
                            &prompt,
                            None,
                        )
                        .await;
                    }
                }
                self.session.listen();
                if !fixture_audio() {
                    let _ = self.backends.audio.start_listen();
                }
                self.sync_hud();
                IpcResponse::ok(
                    req.id,
                    json!({
                        "pill": self.pill().label(),
                        "state": self.session.status(),
                    }),
                )
            }
            IpcMethod::Observe => match self.backends.capture.capture() {
                Ok(frame) => IpcResponse::ok(
                    req.id,
                    json!({
                        "width": frame.width,
                        "height": frame.height,
                        "private_mode": frame.private_mode,
                        "jpeg_len": frame.jpeg.len(),
                    }),
                ),
                Err(err) => IpcResponse::err(req.id, err.to_string()),
            },
            IpcMethod::Act => {
                let line = req
                    .params
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match saiva_protocol::parse_line(line) {
                    ParseOutcome::Command(cmd) => self.act(req.id, cmd, origin),
                    ParseOutcome::Rejected { error, .. } => {
                        IpcResponse::err(req.id, error.to_string())
                    }
                    ParseOutcome::Ignored => IpcResponse::err(req.id, "ignored line"),
                }
            }
            IpcMethod::Annotate => {
                let line = req
                    .params
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("guide clear");
                match annotate_guide_command(line) {
                    Ok(cmd) => self.act(req.id, cmd, origin),
                    Err(err) => IpcResponse::err(req.id, err),
                }
            }
            IpcMethod::Confirm => {
                let (app, title) = if self.session.audit.is_enabled() {
                    self.backends.accessibility.foreground_window()
                } else {
                    (None, None)
                };
                let eval = self
                    .session
                    .policy
                    .evaluate(app.as_deref(), title.as_deref());
                let speaker = self.session.speaker_audit_label();
                if !origin.can_approve_confirm() {
                    let _ = self.session.audit.record(AuditEntry::sanitized(
                        AuditEventType::Confirm,
                        app,
                        title,
                        speaker,
                        None,
                        None,
                        eval.decision,
                        AuditOutcome::Denied,
                        Some("non-physical confirm rejected"),
                    ));
                    return IpcResponse::err(
                        req.id,
                        "Confirm can only be approved by a physical local HUD click",
                    );
                }
                let _ = self.session.audit.record(AuditEntry::sanitized(
                    AuditEventType::Confirm,
                    app,
                    title,
                    speaker,
                    None,
                    None,
                    eval.decision,
                    AuditOutcome::Ok,
                    Some("physical confirm approved"),
                ));
                IpcResponse::ok(req.id, json!({"confirmed": true}))
            }
            IpcMethod::Run => {
                let text = req
                    .params
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if self.session.turn_in_flight || self.session.state == SessionState::Confirming {
                    let accept = self.session.offer_steer(&text, SteerSource::Cli);
                    return IpcResponse::ok(
                        req.id,
                        json!({
                            "steer": format!("{accept:?}"),
                            "pending_confirm": self.session.gate.pending_confirm,
                            "state": self.session.status(),
                        }),
                    );
                }
                if let Some(mode) = req.params.get("mode").and_then(|v| v.as_str()) {
                    if let Some(parsed) = ExecutionMode::parse(mode) {
                        self.session.mode = parsed;
                    }
                }
                match run_turn(
                    &self.plan,
                    &mut self.session,
                    &mut self.backends,
                    &text,
                    None,
                )
                .await
                {
                    Ok(log) => {
                        if let Some(last) = log.reports.last() {
                            let _ = self.backends.hud.show_status(&last.detail);
                        }
                        self.session.finish_turn();
                        self.sync_hud();
                        IpcResponse::ok(
                            req.id,
                            json!({
                                "skipped_llm": log.skipped_llm,
                                "reports": log.reports.iter().map(|r| &r.detail).collect::<Vec<_>>(),
                                "failures": log.failures,
                                "session_memory": log.memory_context,
                                "memory_turns": self.session.memory.len(),
                                "pill": self.pill().label(),
                            }),
                        )
                    }
                    Err(err) => {
                        self.session.finish_turn();
                        self.sync_hud();
                        IpcResponse::err(req.id, err.to_string())
                    }
                }
            }
            IpcMethod::Shutdown => {
                self.session.stop();
                IpcResponse::ok(req.id, json!({"shutdown": true}))
            }
        }
    }

    async fn ingest_voice(&mut self, id: String, params: &serde_json::Value) -> IpcResponse {
        let samples = pcm_from_params(params);
        self.session.voice_active = true;
        match self
            .voice
            .push_pcm(&samples, &mut self.session, &mut self.backends)
        {
            Ok(push) => {
                self.sync_hud();
                if let Some(pcm) = push.utterance {
                    match self.voice.transcribe_authorized_utterance(&pcm).await {
                        Ok(AuthorizedTranscript::Rejected(decision)) => {
                            self.session.active_speaker = None;
                            self.session.finish_turn();
                            self.sync_hud();
                            IpcResponse::ok(
                                id,
                                json!({
                                    "authorized": false,
                                    "rejected": true,
                                    "reason": decision.reason_str(),
                                    "similarity": decision.similarity(),
                                    "duration_ms": decision.duration_ms(),
                                    "pill": self.pill().label(),
                                    "barge_in": push.events.iter().any(|e| matches!(e, saiva_core::VoiceGateEvent::SpeechStarted)),
                                }),
                            )
                        }
                        Ok(AuthorizedTranscript::Authorized {
                            text,
                            speaker,
                            similarity,
                            via,
                            duration_ms,
                        }) => {
                            self.record_accepted_voice(similarity, via, duration_ms);
                            self.session.active_speaker = speaker.clone();
                            self.session.last_transcript = Some(text.clone());
                            if self.session.onboarding {
                                self.session.complete_onboarding();
                                mark_onboarding_done();
                            }
                            match run_turn(
                                &self.plan,
                                &mut self.session,
                                &mut self.backends,
                                &text,
                                None,
                            )
                            .await
                            {
                                Ok(log) => {
                                    self.session.finish_turn();
                                    self.sync_hud();
                                    IpcResponse::ok(
                                        id,
                                        json!({
                                            "authorized": true,
                                            "speaker": speaker,
                                            "similarity": similarity,
                                            "via": via,
                                            "transcript": text,
                                            "skipped_llm": log.skipped_llm,
                                            "reports": log.reports.iter().map(|r| &r.detail).collect::<Vec<_>>(),
                                            "pill": self.pill().label(),
                                            "barge_in": push.events.iter().any(|e| matches!(e, saiva_core::VoiceGateEvent::SpeechStarted)),
                                        }),
                                    )
                                }
                                Err(err) => {
                                    self.session.finish_turn();
                                    self.sync_hud();
                                    IpcResponse::err(id, err.to_string())
                                }
                            }
                        }
                        Err(err) => {
                            self.session.finish_turn();
                            self.sync_hud();
                            IpcResponse::err(id, err.to_string())
                        }
                    }
                } else {
                    IpcResponse::ok(
                        id,
                        json!({
                            "pill": self.pill().label(),
                            "speculative": push.speculative,
                            "barge_in": push.events.iter().any(|e| matches!(e, saiva_core::VoiceGateEvent::SpeechStarted)),
                        }),
                    )
                }
            }
            Err(err) => IpcResponse::err(id, err.to_string()),
        }
    }

    /// After a voice turn, drop microphone audio captured while the turn ran
    /// (TTS playback, clicks) and arm the short post-TTS tail.
    fn discard_audio_captured_during_turn(&mut self) {
        if fixture_audio() {
            return;
        }
        let _ = self.backends.audio.poll_capture_16k();
        self.voice.gate = saiva_core::VoiceGate::new();
        let tail_end = std::time::Instant::now() + POST_TTS_TAIL;
        self.mic_gate_until = Some(match self.mic_gate_until {
            Some(t) if t > tail_end => t,
            _ => tail_end,
        });
    }

    /// Record an accepted voice authorization (score, backend, duration, via)
    /// in the local audit log when SAIVA_AUDIT_LOG=1. Never logs audio.
    fn record_accepted_voice(
        &mut self,
        similarity: Option<f32>,
        via: Option<saiva_brain::VerifiedVia>,
        duration_ms: u64,
    ) {
        if !self.session.audit.is_enabled() || similarity.is_none() && via.is_none() {
            return;
        }
        let (active_app, active_title) = self.backends.accessibility.foreground_window();
        let (backend, threshold) = self
            .voice
            .voice_auth
            .as_ref()
            .map(|a| (a.config().backend.clone(), a.config().threshold))
            .unwrap_or_else(|| ("unknown".to_string(), 0.0));
        let score = similarity
            .map(|s| format!("{s:.3}"))
            .unwrap_or_else(|| "n/a".to_string());
        let via_str = match via {
            Some(saiva_brain::VerifiedVia::TrustWindow) => "trust_window",
            Some(_) => "voiceprint",
            None => "none",
        };
        let detail = format!(
            "voice_auth accepted (score={score}, threshold={threshold:.3}, backend={backend}, via={via_str}, {duration_ms} ms)"
        );
        let _ = self.session.audit.record(AuditEntry::sanitized(
            AuditEventType::Turn,
            active_app,
            active_title,
            self.session.speaker_audit_label(),
            None,
            None,
            saiva_core::PolicyDecisionKind::Allow,
            AuditOutcome::Ok,
            Some(&detail),
        ));
    }

    /// Record how long the voice check and transcription took.
    fn record_stt_timing(&mut self, stt_ms: u128) {
        let detail = format!("timing voice_check_and_stt_ms={stt_ms}");
        let _ = self.session.audit.record(AuditEntry::sanitized(
            AuditEventType::Turn,
            None,
            None,
            self.session.speaker_audit_label(),
            None,
            None,
            saiva_core::PolicyDecisionKind::Allow,
            AuditOutcome::Ok,
            Some(&detail),
        ));
    }

    /// Record a turn error (previously discarded) in the local audit log and stderr.
    fn record_turn_error(&mut self, user_text: &str, err: &str) {
        eprintln!("saiva: voice turn error: {err}");
        if !self.session.audit.is_enabled() {
            return;
        }
        let (active_app, active_title) = self.backends.accessibility.foreground_window();
        let detail = format!("run_turn error: {err}");
        let _ = self.session.audit.record(AuditEntry::sanitized(
            AuditEventType::Error,
            active_app,
            active_title,
            self.session.speaker_audit_label(),
            Some(user_text).filter(|t| !t.is_empty()),
            None,
            saiva_core::PolicyDecisionKind::Allow,
            AuditOutcome::Error,
            Some(&detail),
        ));
    }

    /// Record a rejected live-microphone voice in the local audit log (when
    /// SAIVA_AUDIT_LOG=1) as a denied policy_block entry. Only the rejection
    /// reason and duration are logged; never raw audio or a transcript.
    fn record_rejected_voice(&mut self, decision: &saiva_brain::VoiceAuthDecision) {
        if !self.session.audit.is_enabled() {
            return;
        }
        let (active_app, active_title) = self.backends.accessibility.foreground_window();
        let reason = decision.reason_str().unwrap_or("rejected");
        let (backend, threshold) = self
            .voice
            .voice_auth
            .as_ref()
            .map(|a| (a.config().backend.as_str(), a.config().threshold))
            .unwrap_or(("unknown", 0.0));
        let score_part = match decision.similarity() {
            Some(sim) => format!(", score={sim:.3}, threshold={threshold:.3}"),
            None => format!(", threshold={threshold:.3}"),
        };
        let cand_part = match decision.best_candidate() {
            Some(c) => format!(", candidate={c}"),
            None => String::new(),
        };
        let detail = format!(
            "voice authorization rejected live microphone utterance (reason={reason}, backend={backend}{score_part}{cand_part}, {} ms); skipped STT/LLM",
            decision.duration_ms()
        );
        let _ = self.session.audit.record(AuditEntry::sanitized(
            AuditEventType::PolicyBlock,
            active_app,
            active_title,
            None,
            None,
            None,
            saiva_core::PolicyDecisionKind::Block,
            AuditOutcome::Denied,
            Some(&detail),
        ));
    }

    fn act(&mut self, id: String, cmd: Command, origin: Origin) -> IpcResponse {
        match execute_command(&mut self.session, &mut self.backends, &cmd, origin) {
            Ok(report) => {
                self.session.finish_turn();
                self.sync_hud();
                IpcResponse::ok(
                    id,
                    json!({
                        "outcome": format!("{:?}", report.outcome),
                        "detail": report.detail,
                        "pill": self.pill().label(),
                        "waiting_confirm": self.session.state == SessionState::Confirming,
                    }),
                )
            }
            Err(err) => IpcResponse::err(id, err.to_string()),
        }
    }

    fn reload_plan_if_setup_saved(&mut self) {
        if !saiva_windows::take_llm_setup_reload() {
            return;
        }
        let cfg = AppConfig::load_effective();
        self.stt_language = cfg.voice.stt_language.clone();
        if let Ok(plan) = RoutePlan::from_config(&cfg) {
            self.plan = plan;
        }
    }

    pub async fn poll_local(&mut self) {
        self.reload_plan_if_setup_saved();
        for event in self.backends.hooks.poll() {
            match self.session.handle_hook_event(&event) {
                TakeoverAction::Pause => {
                    self.audit_control(
                        AuditEventType::Turn,
                        AuditOutcome::Ok,
                        "pause trigger=takeover",
                    );
                    let _ = self.backends.input.release_held();
                }
                TakeoverAction::HardStop => {
                    let _ = self.backends.input.release_held();
                    let _ = self.backends.hud.clear_guide();
                    let _ = self.backends.hud.clear_target_cue();
                    if self.session.gesture_config.visual_controls {
                        let _ = self.backends.hud.show_action_fx(&ActionFx::Clear);
                    }
                    let _ = self.backends.audio.interrupt_playback();
                    let _ = self.backends.speech.interrupt();
                }
                TakeoverAction::None => {}
            }
        }
        if self.session.poll_yield_resume(std::time::Instant::now()) && !fixture_audio() {
            let _ = self.backends.audio.start_listen();
            if self.session.state != SessionState::Confirming {
                if let Some(prompt) = self.session.take_resume_prompt() {
                    let _ = run_turn(
                        &self.plan,
                        &mut self.session,
                        &mut self.backends,
                        &prompt,
                        None,
                    )
                    .await;
                    self.session.finish_turn();
                }
            }
        }
        if let Some(text) = saiva_windows::poll_quick_prompt() {
            self.handle_quick_prompt_text(&text).await;
        }
        if self.backends.hud.poll_stop() {
            self.session.pause();
            self.audit_control(
                AuditEventType::Turn,
                AuditOutcome::Ok,
                "pause trigger=hud_stop",
            );
            self.session.voice_active = false;
            self.session.yield_resume_at = None;
            let _ = self.backends.input.release_held();
            let _ = self.backends.hud.clear_guide();
            let _ = self.backends.hud.clear_target_cue();
            if self.session.gesture_config.visual_controls {
                let _ = self.backends.hud.show_action_fx(&ActionFx::Clear);
            }
            let _ = self.backends.audio.interrupt_playback();
            let _ = self.backends.speech.interrupt();
            self.sync_hud();
        }
        if self.backends.hud.poll_toggle() {
            if matches!(
                self.session.state,
                SessionState::Paused | SessionState::Idle | SessionState::Stopped
            ) {
                self.session.resume();
                self.session.listen();
                self.audit_control(
                    AuditEventType::Turn,
                    AuditOutcome::Ok,
                    "resume trigger=pill_toggle",
                );
                if !fixture_audio() {
                    let _ = self.backends.audio.start_listen();
                }
            } else {
                self.session.pause();
                self.audit_control(
                    AuditEventType::Turn,
                    AuditOutcome::Ok,
                    "pause trigger=pill_toggle",
                );
                let _ = self.backends.speech.interrupt();
                let _ = self.backends.audio.interrupt_playback();
            }
            self.sync_hud();
        }
        if self.backends.hooks.poll_hotkey() {
            saiva_windows::request_quick_prompt();
        }
        if self.session.state == SessionState::Confirming {
            if let Some((decision, origin)) = self.backends.hud.poll_confirm() {
                if decision == saiva_core::ConfirmDecision::ApprovedPhysical
                    && origin.can_approve_confirm()
                {
                    let mut executed = false;
                    if let Some(cmd) = self.session.pending_command.clone() {
                        match execute_confirmed(
                            &mut self.session,
                            &mut self.backends,
                            &cmd,
                            (decision, origin),
                        ) {
                            Ok(_) => executed = true,
                            Err(err) => {
                                let _ = self.backends.hud.show_status(&err.to_string());
                            }
                        }
                    }
                    self.audit_control(
                        AuditEventType::Confirm,
                        if executed {
                            AuditOutcome::Ok
                        } else {
                            AuditOutcome::Error
                        },
                        "confirm approved trigger=hud_confirm",
                    );
                    // A refused or failed run must not leave the pill stuck on Confirm.
                    if self.session.state == SessionState::Confirming {
                        self.session.cancel_confirm();
                    }
                    if executed
                        && self.session.resume_goal_after_confirm
                        && !matches!(
                            self.session.state,
                            SessionState::Stopped | SessionState::Paused | SessionState::Confirming
                        )
                    {
                        if let Some(goal) = self.session.task_goal.clone() {
                            self.session.resume_goal_after_confirm = false;
                            if let Err(err) = run_turn(
                                &self.plan,
                                &mut self.session,
                                &mut self.backends,
                                &goal,
                                None,
                            )
                            .await
                            {
                                self.record_turn_error(&goal, &err.to_string());
                            }
                        }
                    }
                    self.session.finish_turn();
                } else {
                    self.session.cancel_confirm();
                    self.audit_control(
                        AuditEventType::Confirm,
                        AuditOutcome::Cancelled,
                        "confirm cancelled trigger=hud_cancel",
                    );
                    if self.session.gesture_config.visual_controls {
                        let _ = self.backends.hud.show_action_fx(&ActionFx::Clear);
                    }
                }
            }
        }
        let pcm = if fixture_audio() {
            Vec::new()
        } else {
            self.backends.audio.poll_capture_16k()
        };
        let now = std::time::Instant::now();
        if self.backends.speech.is_speaking() {
            // Keep the gate closed while TTS plays, plus a short post-TTS tail.
            self.mic_gate_until = Some(now + POST_TTS_TAIL);
        }
        if !pcm.is_empty() {
            if mic_audio_should_be_discarded(
                self.session.state,
                self.backends.speech.is_speaking(),
                self.mic_gate_until,
                now,
            ) {
                // TTS echo / clicks recorded while Thinking or Acting must never
                // become a new utterance. Reset the VAD so a partial echo
                // utterance cannot complete later.
                self.voice.gate = saiva_core::VoiceGate::new();
            } else if matches!(
                self.session.state,
                SessionState::Listening | SessionState::Confirming
            ) {
                let _ = self.ingest_captured_pcm(&pcm).await;
            }
        }
        self.sync_hud();
    }

    async fn handle_quick_prompt_text(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.eq_ignore_ascii_case("resume") {
            self.session.cancel.clear();
            self.session.resume();
            if self.session.state != SessionState::Confirming {
                if let Some(prompt) = self.session.take_resume_prompt() {
                    let _ = run_turn(
                        &self.plan,
                        &mut self.session,
                        &mut self.backends,
                        &prompt,
                        None,
                    )
                    .await;
                }
            }
            self.session.listen();
            self.sync_hud();
            return;
        }
        if self.session.turn_in_flight
            || matches!(
                self.session.state,
                SessionState::Paused | SessionState::Confirming
            )
        {
            let _ = self.session.offer_steer(trimmed, SteerSource::QuickPrompt);
            let _ = self
                .backends
                .hud
                .show_status("Queued steer. A pending Confirm card stays pending.");
            return;
        }
        if let Err(err) = run_turn(
            &self.plan,
            &mut self.session,
            &mut self.backends,
            trimmed,
            None,
        )
        .await
        {
            self.record_turn_error(trimmed, &err.to_string());
        }
        self.session.finish_turn();
        self.sync_hud();
    }

    /// Feed PCM captured from the live microphone through VoiceGate (VAD) and,
    /// once an utterance completes, through Voice Authorization (when enabled)
    /// before STT.
    pub async fn ingest_captured_pcm(&mut self, samples: &[i16]) {
        self.session.voice_active = true;
        if let Ok(push) = self
            .voice
            .push_pcm(samples, &mut self.session, &mut self.backends)
        {
            if let Some(partial) = push.speculative.as_deref() {
                match self.speculative.note_partial(partial) {
                    PartialAction::SafeReflex(saiva_core::SessionReflex::Stop) => {
                        self.session.stop();
                    }
                    PartialAction::SafeReflex(saiva_core::SessionReflex::Pause) => {
                        self.session.pause();
                    }
                    PartialAction::SafeCommand(cmd)
                        if (!self.wake_enabled || !self.session.wake_waiting)
                            && self.session.state != SessionState::Confirming =>
                    {
                        let _ = execute_command(
                            &mut self.session,
                            &mut self.backends,
                            &cmd,
                            saiva_protocol::Origin::LocalUser,
                        );
                    }
                    _ => {}
                }
            }
            if let Some(pcm) = push.utterance {
                // Live microphone utterances go through the exact same
                // VoiceAuthMiddleware gate (pre-STT) as the IPC Voice path.
                // When SAIVA_VOICE_AUTH is off this is identical to plain STT.
                let stt_started = std::time::Instant::now();
                let transcript = self.voice.transcribe_authorized_utterance(&pcm).await;
                // Voiceprint check plus speech-to-text, before the planner runs.
                let stt_ms = stt_started.elapsed().as_millis();
                tracing::info!("timing voice_check_and_stt_ms={stt_ms}");
                match transcript {
                    Ok(AuthorizedTranscript::Rejected(decision)) => {
                        // Unauthorized voice: STT and the LLM were never called.
                        self.session.active_speaker = None;
                        self.record_rejected_voice(&decision);
                        let _ = self
                            .backends
                            .hud
                            .show_status("Voice not recognized; ignoring.");
                    }
                    Ok(AuthorizedTranscript::Authorized {
                        text,
                        speaker,
                        similarity,
                        via,
                        duration_ms,
                    }) if !text.trim().is_empty() => {
                        self.session.active_speaker = speaker;
                        self.session.last_transcript = Some(text.clone());
                        self.record_accepted_voice(similarity, via, duration_ms);
                        self.record_stt_timing(stt_ms);
                        let _ = self.backends.hud.show_status(&format!("\"{text}\""));
                        if self.session.onboarding {
                            self.session.complete_onboarding();
                            mark_onboarding_done();
                        }
                        if self.wake_enabled && self.session.wake_waiting {
                            match self.wake_gate.consider(&text, std::time::Instant::now()) {
                                WakeDecision::Wake => {
                                    self.session.wake_waiting = false;
                                    let _ = self.backends.hud.show_status("Wake phrase heard.");
                                }
                                WakeDecision::Cooldown
                                | WakeDecision::Ignore
                                | WakeDecision::Disarmed => {
                                    self.session.finish_turn();
                                    self.sync_hud();
                                    return;
                                }
                            }
                        } else {
                            let coalesced = self.speculative.finish(&text);
                            if coalesced.speculative_already_applied {
                                self.session.finish_turn();
                                self.sync_hud();
                                return;
                            }
                            if self.session.turn_in_flight {
                                let _ = self.session.offer_steer(&text, SteerSource::Voice);
                            } else if let Err(err) = run_turn(
                                &self.plan,
                                &mut self.session,
                                &mut self.backends,
                                &coalesced.text,
                                None,
                            )
                            .await
                            {
                                self.record_turn_error(&text, &err.to_string());
                            }
                            if self.wake_enabled {
                                self.wake_gate.arm();
                                self.session.wake_waiting = true;
                            }
                        }
                        self.discard_audio_captured_during_turn();
                    }
                    Ok(AuthorizedTranscript::Authorized { .. }) => {}
                    Err(err) => {
                        self.record_turn_error("", &format!("voice transcription failed: {err}"));
                    }
                }
                // Always return cleanly to Listening after a voice turn finishes
                // unless explicitly paused/stopped or awaiting confirmation.
                self.session.finish_turn();
                self.sync_hud();
            }
        }
    }
}

fn pcm_from_params(params: &serde_json::Value) -> Vec<i16> {
    params
        .get("samples")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_i64().map(|n| n as i16))
                .collect()
        })
        .unwrap_or_default()
}

fn onboarding_path() -> std::path::PathBuf {
    runtime_dir().join("onboarding.done")
}

fn onboarding_done() -> bool {
    onboarding_path().exists()
}

fn mark_onboarding_done() {
    let _ = std::fs::write(onboarding_path(), b"1");
}

fn fixture_audio() -> bool {
    std::env::var("SAIVA_STT").ok().as_deref() == Some("fixture")
}

/// Extra time after TTS playback ends during which mic audio is still treated
/// as possible echo.
pub const POST_TTS_TAIL: std::time::Duration = std::time::Duration::from_millis(400);

/// True when captured microphone PCM must be dropped: while the session is
/// Thinking/Acting, while TTS is speaking, or within the post-TTS tail.
pub fn mic_audio_should_be_discarded(
    state: SessionState,
    tts_speaking: bool,
    gate_until: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    tts_speaking
        || matches!(state, SessionState::Thinking | SessionState::Acting)
        || gate_until.is_some_and(|until| now < until)
}

/// Parse an `Annotate` IPC command line, accepting only guide/overlay commands.
pub fn annotate_guide_command(line: &str) -> Result<Command, String> {
    match saiva_protocol::parse_line(line) {
        ParseOutcome::Command(cmd @ Command::Guide(_)) => Ok(cmd),
        ParseOutcome::Command(_) => {
            Err("annotate only accepts guide commands (for example: guide clear)".into())
        }
        _ => Err("bad annotation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotate_accepts_only_guide_commands() {
        assert!(matches!(
            annotate_guide_command("guide clear"),
            Ok(Command::Guide(_))
        ));
        assert!(annotate_guide_command("click 10 10").is_err());
        assert!(annotate_guide_command("type \"hello\"").is_err());
        assert!(annotate_guide_command("press enter").is_err());
    }

    #[test]
    fn mic_gate_discards_during_thinking_acting_tts_and_tail() {
        let now = std::time::Instant::now();
        assert!(!mic_audio_should_be_discarded(
            SessionState::Listening,
            false,
            None,
            now
        ));
        assert!(mic_audio_should_be_discarded(
            SessionState::Thinking,
            false,
            None,
            now
        ));
        assert!(mic_audio_should_be_discarded(
            SessionState::Acting,
            false,
            None,
            now
        ));
        assert!(mic_audio_should_be_discarded(
            SessionState::Listening,
            true,
            None,
            now
        ));
        assert!(mic_audio_should_be_discarded(
            SessionState::Listening,
            false,
            Some(now + std::time::Duration::from_millis(300)),
            now
        ));
        assert!(!mic_audio_should_be_discarded(
            SessionState::Listening,
            false,
            Some(now),
            now + std::time::Duration::from_millis(401)
        ));
        assert_eq!(POST_TTS_TAIL, std::time::Duration::from_millis(400));
    }
}
