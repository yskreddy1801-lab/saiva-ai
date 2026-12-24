//! Wire envelopes, command grammar, and the incremental streaming line parser.

mod browser;
mod command;
mod error;
mod ipc;
mod parser;

pub use browser::{quote_browser_url_arg, validate_browser_launch_url, validate_browser_name};
pub use command::{Command, GuideShape, MouseButton, ParseOutcome, ScrollDir};
pub use error::ProtocolError;
pub use ipc::{
    decode_frame, encode_frame, IpcMethod, IpcRequest, IpcResponse, Origin, PROTOCOL_VERSION,
};
pub use parser::{parse_line, StreamingLineParser};

/// Marker written into `SendInput` `dwExtraInfo` so takeover hooks can ignore
/// synthetic events that SaiVa itself injected.
pub const SYNTHETIC_INPUT_MARKER: usize = 0x0053_4149_5641; // "SAIVA"
