#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("invalid run request: {0}")]
    InvalidRequest(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("session error: {0}")]
    Session(String),
    #[error("runtime error: {0}")]
    Internal(String),
}
