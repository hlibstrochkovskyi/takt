use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IngestStage {
    Preparing,
    FetchingDem,
    FetchingOsm,
    ParsingPbf,
    BuildingGraph,
    ClassifyingBuildings,
    ExtractingWater,
    SavingBundle,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestProgress {
    pub stage: IngestStage,
    /// Normalized progress in `0.0..=1.0`.
    pub fraction: f32,
    pub message: String,
}

pub type ProgressSink = Arc<dyn Fn(IngestProgress) + Send + Sync>;

#[derive(Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
