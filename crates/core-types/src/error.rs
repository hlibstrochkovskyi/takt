use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid bounding box: min ({min_lon}, {min_lat}) must be less than max ({max_lon}, {max_lat})")]
    InvalidBBox {
        min_lon: f64,
        min_lat: f64,
        max_lon: f64,
        max_lat: f64,
    },

    #[error("graph invariant violated: {0}")]
    GraphInvariant(String),

    #[error("DEM grid invariant violated: {0}")]
    DemInvariant(String),

    #[error("invalid coordinate or numeric value: {0}")]
    InvalidNumeric(String),
}
