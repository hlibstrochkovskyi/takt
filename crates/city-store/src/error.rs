use core_types::CoreError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("serialization error: {0}")]
    Codec(String),

    #[error("corrupted .city bundle: {0}")]
    CorruptBundle(String),

    #[error("unsupported .city format version {found} (supported: {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },

    #[error("city validation failed: {0}")]
    Validation(#[from] CoreError),

    #[error("city not found: {0}")]
    NotFound(String),
}
