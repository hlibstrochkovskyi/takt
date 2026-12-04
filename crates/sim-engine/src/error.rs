use thiserror::Error;

#[derive(Debug, Error)]
pub enum SimError {
    #[error("simulation cancelled")]
    Cancelled,

    #[error("invalid simulation configuration: {0}")]
    InvalidConfig(String),

    #[error("empty demand table")]
    EmptyDemand,

    #[error("mass conservation invariant violated: {0}")]
    Invariant(String),
}
