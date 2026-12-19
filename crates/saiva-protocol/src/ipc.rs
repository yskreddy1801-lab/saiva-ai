use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ProtocolError;

pub const PROTOCOL_VERSION: u32 = 1;

/// Who originated a request. Confirm approval is accepted only from
/// [`Origin::LocalPhysical`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    LocalUser,
    LocalPhysical,
    Model,
    Mcp,
    Acp,
    Synthetic,
    Daemon,
}

impl Origin {
    pub fn can_approve_confirm(self) -> bool {
        matches!(self, Origin::LocalPhysical)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcMethod {
    Ping,
    Status,
    Run,
    Stop,
    Pause,
    Resume,
    Observe,
    Act,
    Annotate,
    Confirm,
    Listen,
    Voice,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcRequest {
    pub v: u32,
    pub id: String,
    pub method: IpcMethod,
    #[serde(default)]
    pub origin: Option<Origin>,
    #[serde(default)]
    pub params: Value,
}

impl IpcRequest {
    pub fn new(id: impl Into<String>, method: IpcMethod, params: Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            method,
            origin: Some(Origin::LocalUser),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub v: u32,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl IpcResponse {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// Length-prefixed JSON frame: 4-byte little-endian length + UTF-8 payload.
pub fn encode_frame(value: &impl Serialize) -> Result<Vec<u8>, ProtocolError> {
    let payload =
        serde_json::to_vec(value).map_err(|e| ProtocolError::InvalidFrame(e.to_string()))?;
    let len = u32::try_from(payload.len())
        .map_err(|_| ProtocolError::InvalidFrame("frame too large".into()))?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_frame<T: for<'de> Deserialize<'de>>(buf: &[u8]) -> Result<T, ProtocolError> {
    if buf.len() < 4 {
        return Err(ProtocolError::InvalidFrame("short header".into()));
    }
    let len = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
    if buf.len() < 4 + len {
        return Err(ProtocolError::InvalidFrame("truncated payload".into()));
    }
    serde_json::from_slice(&buf[4..4 + len]).map_err(|e| ProtocolError::InvalidFrame(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trip_frame() {
        let req = IpcRequest::new("1", IpcMethod::Ping, json!({}));
        let bytes = encode_frame(&req).unwrap();
        let decoded: IpcRequest = decode_frame(&bytes).unwrap();
        assert_eq!(decoded.method, IpcMethod::Ping);
        assert_eq!(decoded.id, "1");
    }

    #[test]
    fn only_local_physical_can_approve() {
        assert!(Origin::LocalPhysical.can_approve_confirm());
        assert!(!Origin::Mcp.can_approve_confirm());
        assert!(!Origin::Synthetic.can_approve_confirm());
        assert!(!Origin::Acp.can_approve_confirm());
        assert!(!Origin::Model.can_approve_confirm());
    }
}
