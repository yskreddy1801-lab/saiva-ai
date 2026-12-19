use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("empty command")]
    Empty,
    #[error("unknown command `{0}`")]
    Unknown(String),
    #[error("malformed command: {0}")]
    Malformed(String),
    #[error("unterminated quoted string")]
    UnterminatedQuote,
    #[error("invalid IPC frame: {0}")]
    InvalidFrame(String),
}
