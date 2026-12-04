use thiserror::Error;

#[derive(Debug, Error)]
pub enum TransitError {
    #[error("invalid transit network: {0}")]
    InvalidNetwork(String),

    #[error("GTFS import failed: {0}")]
    Gtfs(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
