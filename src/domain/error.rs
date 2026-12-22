use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RelayError {
    #[error("{0}")]
    InvalidRequest(String),
    #[error("{0}")]
    UnknownModel(String),
    /// Says how to sign in.
    #[error("not signed in: {0}")]
    SignedOut(String),
    #[error("{0}")]
    RateLimited(String),
    #[error("{0}")]
    ContextTooLong(String),
    #[error("could not start `{command}`, is it installed? ({reason})")]
    AgentUnavailable { command: String, reason: String },
    #[error("the agent process ended unexpectedly")]
    AgentExited,
    #[error("agent error: {0}")]
    Agent(String),
}
