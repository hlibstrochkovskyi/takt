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

impl IngestStage {
    /// Share of the import that is done when the stage starts, and what it does.
    pub fn describe(self) -> (f32, &'static str) {
        match self {
            Self::Preparing => (0.02, "Preparing the import"),
            Self::FetchingDem => (0.10, "Fetching elevation tiles"),
            Self::FetchingOsm => (
                0.30,
                "Fetching roads, water, points of interest and buildings",
            ),
            Self::ParsingPbf => (0.30, "Reading the .osm.pbf file"),
            Self::BuildingGraph => (0.60, "Building the road graph"),
            Self::ClassifyingBuildings => (0.78, "Classifying buildings"),
            Self::ExtractingWater => (0.88, "Extracting rivers and lakes"),
            Self::SavingBundle => (0.94, "Saving the city"),
            Self::Completed => (1.0, "City ready"),
        }
    }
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
