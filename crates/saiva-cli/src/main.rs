use clap::{Parser, Subcommand};
use saiva_brain::{download_model, local_model_catalog, AppConfig, HttpFetcher, RoutePlan};
use saiva_cli::{acp, mcp, tui};
use saiva_core::ExecutionMode;
use saiva_daemon::{client_call, run_daemon, Owner};
use saiva_protocol::{IpcMethod, IpcRequest};
use serde_json::json;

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
}

#[derive(Subcommand)]
enum ModelCmd {
    List,
    Download { id: String },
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
            print_json_or(
                cli.json,
                json!({"paused": true, "daemon": false}),
                "paused",
            )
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
