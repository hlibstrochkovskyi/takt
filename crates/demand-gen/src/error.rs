use thiserror::Error;

#[derive(Debug, Error)]
pub enum DemandError {
    #[error("city graph has no routable nodes for demand generation")]
    NoRoutableNodes,

    #[error("invalid demand configuration: {0}")]
    InvalidConfig(String),
}
