use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("desktop is already claimed by another SaiVa owner")]
    ClaimBusy,
    #[error("desktop claim I/O: {0}")]
    ClaimIo(String),
    #[error("session is stopped")]
    Stopped,
    #[error("session is paused; resume before acting")]
    Paused,
    #[error("guide mode never posts input")]
    GuideRefusesAct,
    #[error("action requires local Confirm on the desktop HUD")]
    NeedsConfirm,
    #[error("confirm approval rejected: {0}")]
    ConfirmRejected(String),
    #[error("preflight_failed: {0}; re-observe before acting")]
    PreflightFailed(&'static str),
    #[error("calm guard cancelled the click")]
    CalmCancelled,
    #[error("password fields are never read or typed into")]
    PasswordExcluded,
    #[error("private capture failed closed: {0}")]
    PrivateFailedClosed(String),
    #[error("element #{0} is missing from the cached tree")]
    MissingElement(u32),
    #[error("backend: {0}")]
    Backend(String),
    #[error("{0}")]
    Other(String),
}
