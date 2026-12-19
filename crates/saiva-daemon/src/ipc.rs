use saiva_protocol::{decode_frame, encode_frame, IpcRequest, IpcResponse};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::DaemonError;

pub async fn read_request<R: AsyncRead + Unpin>(reader: &mut R) -> Result<IpcRequest, DaemonError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).await?;
    let len = u32::from_le_bytes(header) as usize;
    if len > 8 * 1024 * 1024 {
        return Err(DaemonError::Ipc("frame too large".into()));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let mut frame = Vec::with_capacity(4 + len);
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    decode_frame(&frame).map_err(|e| DaemonError::Ipc(e.to_string()))
}

pub async fn write_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &IpcResponse,
) -> Result<(), DaemonError> {
    let frame = encode_frame(response).map_err(|e| DaemonError::Ipc(e.to_string()))?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn write_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    request: &IpcRequest,
) -> Result<(), DaemonError> {
    let frame = encode_frame(request).map_err(|e| DaemonError::Ipc(e.to_string()))?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_response<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<IpcResponse, DaemonError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).await?;
    let len = u32::from_le_bytes(header) as usize;
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let mut frame = Vec::with_capacity(4 + len);
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    decode_frame(&frame).map_err(|e| DaemonError::Ipc(e.to_string()))
}

#[cfg(unix)]
pub async fn connect(endpoint: &str) -> Result<tokio::net::UnixStream, DaemonError> {
    Ok(tokio::net::UnixStream::connect(endpoint).await?)
}

#[cfg(windows)]
pub async fn connect(
    endpoint: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, DaemonError> {
    crate::pipe::connect(endpoint).await
}
