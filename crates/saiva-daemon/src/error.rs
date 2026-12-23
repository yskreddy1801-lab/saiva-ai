use thiserror::Error;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Core(#[from] saiva_core::CoreError),
    #[error(transparent)]
    Brain(#[from] saiva_brain::BrainError),
    #[error("ipc: {0}")]
    Ipc(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Config(String),
}
