use city_store::StoreError;
use core_types::CoreError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum IngestError {
    #[error("ingestion cancelled by user")]
    Cancelled,

    #[error("network error: {0}")]
    Network(String),

    #[error("Overpass API failed across all mirrors: {0}")]
    Overpass(String),

    #[error("PBF parsing error: {0}")]
    Pbf(String),

    #[error("DEM error: {0}")]
    Dem(String),

    #[error("empty dataset: {0}")]
    Empty(String),

    #[error("core error: {0}")]
    Core(#[from] CoreError),

    #[error("store error: {0}")]
    Store(#[from] StoreError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
