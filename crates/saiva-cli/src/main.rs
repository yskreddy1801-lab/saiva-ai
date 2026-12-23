use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use saiva_brain::{
    build_embedder, consistent_enrollment_indices, download_model, embed_speaker_utterance,
    embedding_stats, local_model_catalog, read_wav_pcm16, score_against_store, speech_activity,
    AppConfig, HttpFetcher, RoutePlan, VoiceAuthConfig, VoiceAuthMiddleware, VoiceAuthStatus,
    VoiceprintStore, DEFAULT_VOICE_AUTH_THRESHOLD,
};
use saiva_cli::{acp, mcp, tui};
use saiva_core::{
    default_audit_path, AppPolicyEngine, AuditLogger, ExecutionMode, PolicyAction,
    PolicyMatchTarget, SpeakerRole, VoiceGate, VoiceGateEvent,
};
use saiva_daemon::{client_call, run_daemon, runtime_dir, voiceprint_store_path, Owner};
use saiva_protocol::{IpcMethod, IpcRequest};
use serde_json::json;

/// Suggested mixed English + Telugu enrollment phrases (alternating languages)
/// so the stored voiceprint covers both languages the owner speaks.
const BILINGUAL_ENROLL_PHRASES: [&str; 8] = [
    "Hello SaiVa, this is my voice. Please open Google Chrome.",
    "నమస్కారం, నేను సాయి కిరణ్ ని మాట్లాడుతున్నాను.",
    "Scroll down and click the Live button on YouTube.",
    "పైకి స్క్రోల్ చేయి, తర్వాత కిందకి స్క్రోల్ చేయి.",
    "Please type this text in the search box and press enter.",
    "ఈ వచనాన్ని ఇక్కడ టైప్ చేయి, ఆపై స్కిప్ చేయి.",
    "What is the time on the taskbar clock right now?",
    "ఇప్పుడు టాస్క్‌బార్ లో టైమ్ ఎంత ఉందో చెప్పు.",
];

#[derive(Parser)]
#[command(
    name = "saiva",
    about = "SaiVa AI — pure-Rust Windows voice and screen agent"
)]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the resident daemon.
    Daemon {
        #[arg(long, default_value = "dry_run")]
        mode: String,
    },
    /// Run one text or instant command.
    Run {
        #[arg(long)]
        text: String,
        #[arg(long, default_value = "dry_run")]
        mode: String,
        #[arg(long)]
        provider: Option<String>,
    },
    /// Show daemon / session status.
    Status,
    /// Pause the current session.
    Pause,
    /// Resume the resident daemon into Listening.
    Resume,
    /// Stop the current session.
    Stop,
    /// Open the ratatui console.
    Ui,
    /// Serve the MCP JSON-RPC server on stdio.
    Mcp,
    /// ACP uplink entrypoint.
    Acp,
    /// List or download free local STT models.
    Models {
        #[command(subcommand)]
        action: ModelCmd,
    },
    /// Enter Listening on the resident daemon.
    Listen,
    /// Manage local voice authorization profiles (enroll, list, remove, status).
    Voice {
        #[command(subcommand)]
        action: VoiceCmd,
    },
    /// Inspect or configure per-app privacy & permission policy rules.
    Policy {
        #[command(subcommand)]
        action: PolicyCmd,
    },
    /// Inspect the local structured JSONL audit log.
    Audit {
        #[command(subcommand)]
        action: AuditCmd,
    },
    /// Open the native Windows dialog to choose an LLM provider and API key.
    Setup,
    /// Show or update non-secret SaiVa configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// Show or clear persistent local conversation memory.
    Memory {
        #[command(subcommand)]
        action: MemoryCmd,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the effective non-secret config.
    Show,
    /// Set custom planner instructions (bounded, sanitized).
    SetInstructions { text: String },
}

#[derive(Subcommand)]
enum MemoryCmd {
    /// Print persisted local memory (already redacted).
    Show,
    /// Delete the local memory file.
    Clear,
}

#[derive(Subcommand)]
enum ModelCmd {
    List,
    Download { id: String },
}

#[derive(Subcommand)]
enum VoiceCmd {
    /// Enroll a speaker voiceprint from microphone samples or 16-bit PCM WAV files.
    Enroll {
        name: String,
        #[arg(long, default_value = "owner")]
        role: String,
        #[arg(long, default_value_t = 8)]
        samples: usize,
        /// Optional WAV file(s) to enroll from instead of live microphone capture.
        #[arg(long)]
        wav: Vec<PathBuf>,
    },
    /// List enrolled speaker voiceprints.
    List,
    /// Remove an enrolled speaker voiceprint by name or ID.
    Remove { name: String },
    /// Show voice authorization status.
    Status,
    /// Score one or more WAV files against enrolled voiceprints (does not change the threshold).
    Score {
        /// 16-bit PCM WAV file(s) to score.
        #[arg(long, required = true)]
        wav: Vec<PathBuf>,
    },
    /// Report pairwise and vs-store similarity stats for calibration. Never lowers the threshold.
    Calibrate {
        /// 16-bit PCM WAV file(s) from the enrolled speaker.
        #[arg(long, required = true)]
        wav: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PolicyCmd {
    /// Show app policy status and summary.
    Status,
    /// List effective built-in and custom policy rules.
    List,
    /// Evaluate policy decision for an app name and/or window title.
    Check {
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },
    /// Add or update a custom rule (allow | no_cloud_vision | block).
    Set {
        pattern: String,
        action: String,
        #[arg(long = "match", default_value = "any")]
        target: String,
    },
    /// Remove a custom rule by pattern.
    Remove { pattern: String },
}

#[derive(Subcommand)]
enum AuditCmd {
    /// Show the most recent JSONL audit log entries.
    Tail {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

// Keep every task on the thread that created the HUD windows. Win32 sends
// messages synchronously to a window's owner thread, so repainting the HUD
// from a multi-thread Tokio worker deadlocks the daemon on Windows.
#[cfg_attr(windows, tokio::main(flavor = "current_thread"))]
#[cfg_attr(not(windows), tokio::main)]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    if let Err(err) = dispatch(cli).await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn dispatch(cli: Cli) -> Result<(), String> {
    match cli.command {
        Commands::Daemon { mode } => {
            let mode = ExecutionMode::parse(&mode).unwrap_or(ExecutionMode::DryRun);
            run_daemon(mode).await.map_err(|e| e.to_string())
        }
        Commands::Run {
            text,
            mode,
            provider,
        } => {
            let mut cfg = AppConfig::load_effective();
            if let Some(p) = provider {
                cfg.routing.brain = p;
            }
            let _plan = RoutePlan::from_config(&cfg).map_err(|e| e.to_string())?;
            if let Ok(resp) = client_call(IpcRequest::new(
                "run",
                IpcMethod::Run,
                json!({"text": text, "mode": mode}),
            ))
            .await
            {
                return print_resp(cli.json, resp);
            }
            let parsed = ExecutionMode::parse(&mode).unwrap_or(ExecutionMode::DryRun);
            let mut owner = Owner::start(parsed).map_err(|e| e.to_string())?;
            let resp = owner
                .handle(IpcRequest::new(
                    "run",
                    IpcMethod::Run,
                    json!({"text": text, "mode": mode}),
                ))
                .await;
            print_resp(cli.json, resp)
        }
        Commands::Status => {
            if let Ok(resp) =
                client_call(IpcRequest::new("status", IpcMethod::Status, json!({}))).await
            {
                return print_resp(cli.json, resp);
            }
            let mut owner = Owner::start(ExecutionMode::DryRun).map_err(|e| e.to_string())?;
            let resp = owner
                .handle(IpcRequest::new("status", IpcMethod::Status, json!({})))
                .await;
            print_resp(cli.json, resp)
        }
        Commands::Pause => {
            if let Ok(resp) =
                client_call(IpcRequest::new("pause", IpcMethod::Pause, json!({}))).await
            {
                return print_resp(cli.json, resp);
            }
            print_json_or(cli.json, json!({"paused": true, "daemon": false}), "paused")
        }
        Commands::Resume => {
            if let Ok(resp) =
                client_call(IpcRequest::new("resume", IpcMethod::Resume, json!({}))).await
            {
                return print_resp(cli.json, resp);
            }
            let mut owner = Owner::start(ExecutionMode::DryRun).map_err(|e| e.to_string())?;
            let resp = owner
                .handle(IpcRequest::new("resume", IpcMethod::Resume, json!({})))
                .await;
            print_resp(cli.json, resp)
        }
        Commands::Stop => {
            if let Ok(resp) = client_call(IpcRequest::new("stop", IpcMethod::Stop, json!({}))).await
            {
                return print_resp(cli.json, resp);
            }
            print_json_or(
                cli.json,
                json!({"stopped": true, "daemon": false}),
                "stopped",
            )
        }
        Commands::Ui => tui::run_tui().await.map_err(|e| e.to_string()),
        Commands::Mcp => {
            let mut owner = Owner::start(ExecutionMode::DryRun).map_err(|e| e.to_string())?;
            mcp::serve_stdio(&mut owner)
                .await
                .map_err(|e| e.to_string())
        }
        Commands::Acp => {
            let mut owner = Owner::start(ExecutionMode::DryRun).map_err(|e| e.to_string())?;
            acp::serve_stdio(&mut owner)
                .await
                .map_err(|e| e.to_string())
        }
        Commands::Listen => {
            if let Ok(resp) =
                client_call(IpcRequest::new("listen", IpcMethod::Listen, json!({}))).await
            {
                return print_resp(cli.json, resp);
            }
            let mut owner = Owner::start(ExecutionMode::DryRun).map_err(|e| e.to_string())?;
            let resp = owner
                .handle(IpcRequest::new("listen", IpcMethod::Listen, json!({})))
                .await;
            print_resp(cli.json, resp)
        }
        Commands::Voice { action } => handle_voice_cmd(cli.json, action).await,
        Commands::Models { action } => match action {
            ModelCmd::List => {
                let catalog = local_model_catalog();
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&catalog).unwrap());
                } else {
                    for model in catalog {
                        println!(
                            "{}  {}{}",
                            model.id,
                            model.repo,
                            if model.default { "  (default)" } else { "" }
                        );
                    }
                }
                Ok(())
            }
            ModelCmd::Download { id } => {
                let fetcher = HttpFetcher::new().map_err(|e| e.to_string())?;
                let dir = dirs_models();
                let path = download_model(&id, &dir, &fetcher).map_err(|e| e.to_string())?;
                print_json_or(
                    cli.json,
                    json!({"downloaded": id, "path": path}),
                    &format!("downloaded {id}"),
                )
            }
        },
        Commands::Policy { action } => dispatch_policy(cli.json, action),
        Commands::Audit { action } => dispatch_audit(cli.json, action),
        Commands::Setup => match saiva_windows::open_llm_setup_dialog() {
            Ok(true) => print_json_or(cli.json, json!({"saved": true}), "saved LLM provider setup"),
            Ok(false) => print_json_or(
                cli.json,
                json!({"saved": false, "cancelled": true}),
                "setup cancelled",
            ),
            Err(err) => Err(err),
        },
        Commands::Config { action } => dispatch_config(cli.json, action),
        Commands::Memory { action } => dispatch_memory(cli.json, action),
    }
}

fn dispatch_config(as_json: bool, action: ConfigCmd) -> Result<(), String> {
    match action {
        ConfigCmd::Show => {
            let cfg = AppConfig::load_effective();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "brain": cfg.routing.brain,
                        "speech": cfg.routing.speech,
                        "local_only": cfg.voice.local_only,
                        "wake_word": cfg.voice.wake_word,
                        "wake_word_supported": AppConfig::wake_word_supported(),
                        "wake_word_kws_model_ready": AppConfig::wake_word_kws_model_ready(),
                        "wake_phrase": cfg.wake_phrase(),
                        "custom_instructions": cfg.custom_instructions,
                        "memory_enabled": cfg.memory.enabled,
                        "memory_max_turns": cfg.memory.max_turns,
                    }))
                    .unwrap()
                );
            } else {
                println!("brain: {}", cfg.routing.brain);
                println!("speech: {}", cfg.routing.speech);
                println!("local_only: {}", cfg.voice.local_only);
                println!("wake_word: {}", cfg.voice.wake_word);
                println!(
                    "wake_word_supported: {} (local VAD+STT phrase mode; dedicated KWS model ready: {})",
                    AppConfig::wake_word_supported(),
                    AppConfig::wake_word_kws_model_ready()
                );
                println!("wake_phrase: {}", cfg.wake_phrase());
                println!("memory.enabled: {}", cfg.memory.enabled);
                println!("custom_instructions: {}", cfg.custom_instructions);
            }
            Ok(())
        }
        ConfigCmd::SetInstructions { text } => {
            let path = AppConfig::default_config_path();
            let mut cfg = if path.exists() {
                AppConfig::load(&path).map_err(|e| e.to_string())?
            } else {
                AppConfig::default()
            };
            cfg.custom_instructions = saiva_core::sanitize_custom_instructions(&text);
            saiva_brain::write_config_atomic(&path, &cfg).map_err(|e| e.to_string())?;
            print_json_or(
                as_json,
                json!({"saved": true, "chars": cfg.custom_instructions.chars().count()}),
                "saved custom instructions",
            )
        }
    }
}

fn dispatch_memory(as_json: bool, action: MemoryCmd) -> Result<(), String> {
    let path = saiva_core::memory_path(&runtime_dir());
    match action {
        MemoryCmd::Show => {
            let file = saiva_core::load_memory(&path);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&file).unwrap());
            } else if file.turns.is_empty() {
                println!("memory is empty ({})", path.display());
            } else {
                print!("{}", saiva_core::format_persistent_context(&file));
            }
            Ok(())
        }
        MemoryCmd::Clear => {
            saiva_core::clear_memory_file(&path)?;
            print_json_or(as_json, json!({"cleared": true}), "cleared local memory")
        }
    }
}

fn dispatch_policy(as_json: bool, action: PolicyCmd) -> Result<(), String> {
    let rt = runtime_dir();
    let mut engine = AppPolicyEngine::from_env(&rt);
    match action {
        PolicyCmd::Status => {
            let summary = engine.summary();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&summary).unwrap());
            } else {
                println!(
                    "app_policy: {} (builtin: {}, custom: {}, total: {})",
                    if summary.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    summary.builtin_rules,
                    summary.custom_rules,
                    summary.total_rules
                );
                if let Some(path) = summary.config_path {
                    println!("config_path: {path}");
                }
            }
            Ok(())
        }
        PolicyCmd::List => {
            let rules = engine.effective_rules();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rules).unwrap());
            } else {
                for rule in rules {
                    println!(
                        "{:<16} {:<6} {:<8} {}",
                        rule.action.as_str(),
                        rule.target.as_str(),
                        if rule.builtin { "builtin" } else { "custom" },
                        rule.pattern
                    );
                }
            }
            Ok(())
        }
        PolicyCmd::Check { app, title } => {
            let eval = engine.evaluate_preview(app.as_deref(), title.as_deref());
            if as_json {
                println!("{}", serde_json::to_string_pretty(&eval).unwrap());
            } else {
                let matched = eval
                    .matched_rule
                    .as_ref()
                    .map(|r| format!("{} ({})", r.pattern, r.target.as_str()))
                    .unwrap_or_else(|| "none".into());
                println!(
                    "decision={} (engine={}) matched={matched}",
                    eval.decision.as_str(),
                    if eval.enabled { "enabled" } else { "disabled" }
                );
            }
            Ok(())
        }
        PolicyCmd::Set {
            pattern,
            action,
            target,
        } => {
            let parsed_action = PolicyAction::parse(&action).ok_or_else(|| {
                format!("invalid action {action:?}; expected allow, no_cloud_vision, or block")
            })?;
            let parsed_target = PolicyMatchTarget::parse(&target).ok_or_else(|| {
                format!("invalid --match {target:?}; expected app, title, or any")
            })?;
            let rule = engine
                .set_rule(pattern, parsed_action, parsed_target)
                .map_err(|e| e.to_string())?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rule).unwrap());
            } else {
                println!(
                    "set rule: {} {} ({})",
                    rule.action.as_str(),
                    rule.pattern,
                    rule.target.as_str()
                );
            }
            Ok(())
        }
        PolicyCmd::Remove { pattern } => {
            let removed = engine.remove_rule(&pattern).map_err(|e| e.to_string())?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"pattern": pattern, "removed": removed}))
                        .unwrap()
                );
            } else if removed {
                println!("removed custom rule: {pattern}");
            } else {
                println!("no custom rule found matching: {pattern}");
            }
            Ok(())
        }
    }
}

fn dispatch_audit(as_json: bool, action: AuditCmd) -> Result<(), String> {
    let rt = runtime_dir();
    let path = default_audit_path(&rt);
    match action {
        AuditCmd::Tail { limit } => {
            let entries = AuditLogger::tail(&path, limit).map_err(|e| e.to_string())?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&entries).unwrap());
            } else if entries.is_empty() {
                println!("no audit entries found at {}", path.display());
            } else {
                for entry in entries {
                    println!(
                        "{}  {:?}  policy={}  outcome={:?}  app={}  detail={}",
                        entry.ts_utc,
                        entry.event_type,
                        entry.policy_decision.as_str(),
                        entry.outcome,
                        entry.active_app.as_deref().unwrap_or("-"),
                        entry.detail.as_deref().unwrap_or("-")
                    );
                }
            }
            Ok(())
        }
    }
}

fn print_resp(json: bool, resp: saiva_protocol::IpcResponse) -> Result<(), String> {
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "request failed".into()));
    }
    print_json_or(json, resp.result.unwrap_or(json!({})), "ok")
}

fn print_json_or(as_json: bool, value: serde_json::Value, text: &str) -> Result<(), String> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        println!("{text}");
        if !value.is_null() && value != json!({}) && value != json!("ok") {
            println!("{value}");
        }
    }
    Ok(())
}

fn dirs_models() -> std::path::PathBuf {
    saiva_brain::default_model_dir()
}

async fn handle_voice_cmd(as_json: bool, action: VoiceCmd) -> Result<(), String> {
    let store_path = voiceprint_store_path();
    let model_dir = dirs_models();
    match action {
        VoiceCmd::List => {
            let store = VoiceprintStore::load(&store_path).map_err(|e| e.to_string())?;
            let items: Vec<serde_json::Value> = store
                .profiles()
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "role": p.role,
                        "samples": p.embeddings.len(),
                        "dim": p.centroid.len(),
                        "updated_at_unix": p.updated_at_unix,
                    })
                })
                .collect();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&items).unwrap());
            } else if items.is_empty() {
                println!("No enrolled speakers in {}", store_path.display());
            } else {
                for p in store.profiles() {
                    println!(
                        "{}  role={}  samples={}  id={}",
                        p.name,
                        p.role,
                        p.embeddings.len(),
                        p.id
                    );
                }
            }
            Ok(())
        }
        VoiceCmd::Remove { name } => {
            let mut store = VoiceprintStore::load(&store_path).map_err(|e| e.to_string())?;
            let removed = store.remove(&name);
            if removed {
                store.save(&store_path).map_err(|e| e.to_string())?;
            }
            print_json_or(
                as_json,
                json!({"removed": removed, "name": name, "remaining": store.len()}),
                if removed {
                    "removed speaker"
                } else {
                    "speaker not found"
                },
            )
        }
        VoiceCmd::Status => {
            if let Ok(resp) = client_call(IpcRequest::new(
                "voice-status",
                IpcMethod::Status,
                json!({}),
            ))
            .await
            {
                if resp.ok {
                    if let Some(va) = resp.result.as_ref().and_then(|r| r.get("voice_auth")) {
                        return print_json_or(as_json, va.clone(), "voice_auth (live daemon)");
                    }
                }
            }
            let status = if let Some(auth) = VoiceAuthMiddleware::from_env(&store_path, &model_dir)
            {
                auth.status()
            } else {
                let count = VoiceprintStore::load(&store_path)
                    .map(|s| s.len())
                    .unwrap_or(0);
                VoiceAuthStatus::disabled(count)
            };
            print_json_or(
                as_json,
                serde_json::to_value(&status).unwrap_or_else(|_| json!({})),
                "voice_auth (local)",
            )
        }
        VoiceCmd::Enroll {
            name,
            role,
            samples,
            wav,
        } => {
            let parsed_role = SpeakerRole::parse(&role).ok_or_else(|| {
                format!("invalid role '{role}' (expected owner, guest, or readonly)")
            })?;
            let cfg = VoiceAuthConfig::from_env(&store_path, &model_dir);
            let mut embedder = build_embedder(&cfg).map_err(|e| e.to_string())?;
            let mut embeddings = Vec::new();

            if !wav.is_empty() {
                for path in &wav {
                    let pcm = read_wav_pcm16(path).map_err(|e| e.to_string())?;
                    let activity = speech_activity(&pcm);
                    if !activity.usable_for_enrollment() {
                        eprintln!(
                            "Skipping {}: not enough clear speech (speech {}ms, voiced {}ms, level {:.1} dBFS)",
                            path.display(),
                            activity.active_ms,
                            activity.voiced_ms,
                            activity.speech_dbfs
                        );
                        continue;
                    }
                    let emb =
                        embed_speaker_utterance(&mut *embedder, &pcm).map_err(|e| e.to_string())?;
                    embeddings.push(emb);
                }
            } else {
                let target = samples.max(1);
                let mut backends = saiva_windows::desktop_backends();
                backends.audio.start_listen().map_err(|e| e.to_string())?;
                let mut gate = VoiceGate::new();
                eprintln!(
                    "Enrolling '{name}' ({parsed_role}) using '{}' embedder: speak {target} sample phrase(s) (>= 1.5s each).",
                    embedder.name()
                );
                eprintln!(
                    "For reliable English + Telugu voice recognition, alternate English and Telugu phrases in your normal voice, on the mic you usually use:"
                );
                for (i, phrase) in BILINGUAL_ENROLL_PHRASES.iter().enumerate() {
                    eprintln!("  {}. {phrase}", i + 1);
                }
                eprintln!(
                    "Sample 1/{target}: please say -> {}",
                    BILINGUAL_ENROLL_PHRASES[0]
                );
                let deadline = Instant::now() + Duration::from_secs(60 * target as u64);
                while embeddings.len() < target && Instant::now() < deadline {
                    let pcm = backends.audio.poll_capture_16k();
                    if pcm.is_empty() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        continue;
                    }
                    for event in gate.push(&pcm) {
                        if let VoiceGateEvent::Utterance { pcm: utt } = event {
                            let ms = (utt.len() as u64 * 1000) / saiva_core::SAMPLE_RATE_HZ as u64;
                            if ms < cfg.min_utterance_ms {
                                eprintln!(
                                    "Sample too short ({ms}ms < {}ms); please speak a bit longer...",
                                    cfg.min_utterance_ms
                                );
                                continue;
                            }
                            let activity = speech_activity(&utt);
                            if !activity.usable_for_enrollment() {
                                eprintln!(
                                    "Sample rejected: not enough clear speech (speech {}ms, voiced {}ms, level {:.1} dBFS). Please speak a full phrase of at least 1.5 seconds...",
                                    activity.active_ms, activity.voiced_ms, activity.speech_dbfs
                                );
                                continue;
                            }
                            let emb = embed_speaker_utterance(&mut *embedder, &utt)
                                .map_err(|e| e.to_string())?;
                            embeddings.push(emb);
                            eprintln!("Captured sample {}/{target} ({ms}ms)", embeddings.len());
                            if embeddings.len() >= target {
                                break;
                            }
                            eprintln!(
                                "Sample {}/{target}: please say -> {}",
                                embeddings.len() + 1,
                                BILINGUAL_ENROLL_PHRASES
                                    [embeddings.len() % BILINGUAL_ENROLL_PHRASES.len()]
                            );
                        }
                    }
                }
                let _ = backends.audio.stop_listen();
                if embeddings.is_empty() {
                    return Err("timed out waiting for speech samples during enrollment".into());
                }
            }

            // Drop samples that disagree with every other sample (noise bursts
            // or a different voice) so they cannot pollute the stored voiceprint.
            let keep = consistent_enrollment_indices(&embeddings);
            if keep.len() < embeddings.len() {
                eprintln!(
                    "Dropping {} inconsistent enrollment sample(s)",
                    embeddings.len() - keep.len()
                );
                embeddings = keep.iter().map(|&i| embeddings[i].clone()).collect();
            }
            if embeddings.is_empty() {
                return Err("no usable enrollment samples; please run voice enroll again".into());
            }

            let mut store = VoiceprintStore::load(&store_path).map_err(|e| e.to_string())?;
            let profile = store
                .enroll_with_meta(
                    &name,
                    parsed_role,
                    embeddings,
                    Some(embedder.name()),
                    Some(embedder.version()),
                )
                .map_err(|e| e.to_string())?;
            store.save(&store_path).map_err(|e| e.to_string())?;
            print_json_or(
                as_json,
                json!({
                    "enrolled": true,
                    "id": profile.id,
                    "name": profile.name,
                    "role": profile.role,
                    "samples": profile.embeddings.len(),
                    "backend": embedder.name(),
                    "store": store_path,
                }),
                &format!(
                    "enrolled '{}' (role={}, samples={}, id={})",
                    profile.name,
                    profile.role,
                    profile.embeddings.len(),
                    profile.id
                ),
            )
        }
        VoiceCmd::Score { wav } => {
            let cfg = VoiceAuthConfig::from_env(&store_path, &model_dir);
            let mut embedder = build_embedder(&cfg).map_err(|e| e.to_string())?;
            let store = VoiceprintStore::load(&store_path).map_err(|e| e.to_string())?;
            let mut reports = Vec::new();
            for path in &wav {
                let pcm = read_wav_pcm16(path).map_err(|e| e.to_string())?;
                let report = score_against_store(&mut *embedder, &store, &pcm, cfg.threshold)
                    .map_err(|e| e.to_string())?;
                reports.push(json!({
                    "wav": path,
                    "duration_ms": report.duration_ms,
                    "threshold": report.threshold,
                    "best_name": report.best_name,
                    "best_similarity": report.best_similarity,
                    "accepted": report.best_similarity.is_some_and(|s| s >= report.threshold),
                    "scores": report.scores.iter().map(|(n, s)| json!({"name": n, "similarity": s})).collect::<Vec<_>>(),
                }));
            }
            print_json_or(
                as_json,
                json!({
                    "threshold": cfg.threshold,
                    "default_threshold": DEFAULT_VOICE_AUTH_THRESHOLD,
                    "reports": reports,
                    "note": "threshold is not changed by voice score",
                }),
                "voice score (threshold unchanged)",
            )
        }
        VoiceCmd::Calibrate { wav } => {
            let cfg = VoiceAuthConfig::from_env(&store_path, &model_dir);
            let mut embedder = build_embedder(&cfg).map_err(|e| e.to_string())?;
            let store = VoiceprintStore::load(&store_path).map_err(|e| e.to_string())?;
            let mut embeddings = Vec::new();
            let mut vs_store = Vec::new();
            for path in &wav {
                let pcm = read_wav_pcm16(path).map_err(|e| e.to_string())?;
                let activity = speech_activity(&pcm);
                let emb =
                    embed_speaker_utterance(&mut *embedder, &pcm).map_err(|e| e.to_string())?;
                embeddings.push(emb);
                if !store.is_empty() {
                    let report = score_against_store(&mut *embedder, &store, &pcm, cfg.threshold)
                        .map_err(|e| e.to_string())?;
                    vs_store.push(json!({
                        "wav": path,
                        "duration_ms": report.duration_ms,
                        "active_ms": activity.active_ms,
                        "voiced_ms": activity.voiced_ms,
                        "best_similarity": report.best_similarity,
                    }));
                }
            }
            let (min, median, max) = embedding_stats(&embeddings);
            print_json_or(
                as_json,
                json!({
                    "samples": embeddings.len(),
                    "threshold": cfg.threshold,
                    "default_threshold": DEFAULT_VOICE_AUTH_THRESHOLD,
                    "pairwise_min": min,
                    "pairwise_median": median,
                    "pairwise_max": max,
                    "vs_store": vs_store,
                    "note": "calibration reports similarity stats only; it never lowers the default security threshold",
                }),
                "voice calibrate (threshold unchanged)",
            )
        }
    }
}
