//! Resident daemon: DesktopClaim, local IPC, and the single-owner event loop.

mod error;
mod ipc;
mod owner;
mod paths;
#[cfg(windows)]
mod pipe;
mod server;

pub use error::DaemonError;
pub use ipc::{connect, read_request, read_response, write_request, write_response};
pub use owner::Owner;
pub use paths::{endpoint, lock_path, runtime_dir, voiceprint_store_path};
pub use server::{client_call, run_daemon};
