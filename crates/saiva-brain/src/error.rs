use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrainError {
    #[error("brain role is required")]
    BrainRequired,
    #[error("unknown role binding `{0}`")]
    UnknownBinding(String),
    #[error("cloud STT refused: wake-word / local-only mode is on")]
    CloudSttRefused,
    #[error("loopback STT refused non-local endpoint `{0}`")]
    NonLoopback(String),
    #[error("model hash mismatch for {path}: expected {expected}, got {actual}")]
    HashMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("config: {0}")]
    Config(String),
    #[error("provider: {0}")]
    Provider(String),
    #[error("io: {0}")]
    Io(String),
    #[error(transparent)]
    Core(#[from] saiva_core::CoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
