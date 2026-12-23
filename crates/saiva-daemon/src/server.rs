use saiva_core::ExecutionMode;
use saiva_protocol::IpcMethod;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;
use tracing::info;

use crate::error::DaemonError;
use crate::ipc::{read_request, write_response};
use crate::owner::Owner;
use crate::paths::endpoint;

/// Tick for mic, hotkey and HUD polling. A voice turn holds the loop for many
/// seconds; skipped ticks must not be replayed back to back afterwards.
fn local_poll_interval() -> tokio::time::Interval {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick
}

pub async fn run_daemon(mode: ExecutionMode) -> Result<(), DaemonError> {
    saiva_windows::maybe_prompt_llm_setup_on_startup();
    let started = Owner::start(mode)?;
    let cancel = started.session.cancel.clone();
    let owner = std::sync::Arc::new(Mutex::new(started));
    info!("SaiVa daemon listening on {}", endpoint());
    #[cfg(unix)]
    {
        serve_unix(owner, cancel).await
    }
    #[cfg(windows)]
    {
        serve_pipe(owner, cancel).await
    }
}

#[cfg(unix)]
async fn serve_unix(
    owner: std::sync::Arc<Mutex<Owner>>,
    cancel: saiva_core::WorkCancel,
) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::paths::runtime_dir();
    std::fs::create_dir_all(&dir)?;
    let sock = crate::paths::endpoint();
    let _ = std::fs::remove_file(&sock);
    let listener = tokio::net::UnixListener::bind(&sock)?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o700))?;
    let mut tick = local_poll_interval();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let client = owner.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    let _ = handle_stream(stream, client, cancel).await;
                });
            }
            _ = tick.tick() => {
                owner.lock().await.poll_local().await;
            }
        }
    }
}

#[cfg(windows)]
async fn serve_pipe(
    owner: std::sync::Arc<Mutex<Owner>>,
    cancel: saiva_core::WorkCancel,
) -> Result<(), DaemonError> {
    let mut listener = crate::pipe::PipeListener::bind(&endpoint())?;
    let mut tick = local_poll_interval();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let stream = accepted?;
                let client = owner.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    let _ = handle_stream(stream, client, cancel).await;
                });
            }
            _ = tick.tick() => {
                owner.lock().await.poll_local().await;
            }
        }
    }
}

async fn handle_stream<S>(
    mut stream: S,
    owner: std::sync::Arc<Mutex<Owner>>,
    cancel: saiva_core::WorkCancel,
) -> Result<(), DaemonError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_request(&mut stream).await {
            Ok(req) => req,
            Err(_) => break,
        };
        let shutdown = req.method == IpcMethod::Shutdown;
        if matches!(
            req.method,
            IpcMethod::Stop | IpcMethod::Pause | IpcMethod::Shutdown
        ) {
            cancel.request();
        }
        let resp = owner.lock().await.handle(req).await;
        write_response(&mut stream, &resp).await?;
        if shutdown {
            std::process::exit(0);
        }
    }
    Ok(())
}

pub async fn client_call(
    request: saiva_protocol::IpcRequest,
) -> Result<saiva_protocol::IpcResponse, DaemonError> {
    let mut stream = crate::ipc::connect(&endpoint()).await?;
    crate::ipc::write_request(&mut stream, &request).await?;
    crate::ipc::read_response(&mut stream).await
}
