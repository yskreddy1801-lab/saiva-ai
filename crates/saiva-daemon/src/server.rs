use saiva_core::ExecutionMode;
use saiva_protocol::IpcMethod;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;
use tracing::info;

use crate::error::DaemonError;
use crate::ipc::{read_request, write_response};
use crate::owner::Owner;
use crate::paths::endpoint;

pub async fn run_daemon(mode: ExecutionMode) -> Result<(), DaemonError> {
    let owner = std::sync::Arc::new(Mutex::new(Owner::start(mode)?));
    info!("SaiVa daemon listening on {}", endpoint());
    #[cfg(unix)]
    {
        serve_unix(owner).await
    }
    #[cfg(windows)]
    {
        serve_pipe(owner).await
    }
}

#[cfg(unix)]
async fn serve_unix(owner: std::sync::Arc<Mutex<Owner>>) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::paths::runtime_dir();
    std::fs::create_dir_all(&dir)?;
    let sock = crate::paths::endpoint();
    let _ = std::fs::remove_file(&sock);
    let listener = tokio::net::UnixListener::bind(&sock)?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o700))?;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(20));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let client = owner.clone();
                tokio::spawn(async move {
                    let _ = handle_stream(stream, client).await;
                });
            }
            _ = tick.tick() => {
                owner.lock().await.poll_local().await;
            }
        }
    }
}

#[cfg(windows)]
async fn serve_pipe(owner: std::sync::Arc<Mutex<Owner>>) -> Result<(), DaemonError> {
    let mut listener = crate::pipe::PipeListener::bind(&endpoint())?;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(20));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let stream = accepted?;
                let client = owner.clone();
                tokio::spawn(async move {
                    let _ = handle_stream(stream, client).await;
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
