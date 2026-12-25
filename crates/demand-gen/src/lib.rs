pub mod building_weights;
mod day_plan;
pub mod error;
mod gateways;
pub mod patterns;
pub mod prng;
mod trips;
mod zones;

pub use building_weights::{
    compute_node_weights_for_population, estimate_realistic_population, DemandBrush,
    NodeActivityWeights,
};
pub use error::DemandError;
pub use patterns::{DemandPatterns, DesireLine, H3ZoneSummary};
pub use prng::SplitMix64;
pub use trips::{TripKind, TripTable};

use core_types::{CityWorld, StageTiming};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemandConfig {
    /// Residents of the city.
    pub population: u32,
    /// People that one simulated traveller stands for. `0` chooses 1 up to 150,000 residents, 2 up
    /// to 400,000, 4 up to 1 million and 8 above.
    pub agent_scale: u16,
    /// Commuters from outside the city, as a share of its residents (`0.0..=0.45`).
    pub external_commuter_share: f32,
    /// Number of the busiest zone pairs to report.
    pub max_desire_lines: usize,
    pub seed: u64,
    /// Changes of the demand in districts.
    pub brushes: Vec<DemandBrush>,
}

impl Default for DemandConfig {
    fn default() -> Self {
        Self {
            population: 60_000,
            agent_scale: 0,
            external_commuter_share: 0.14,
            max_desire_lines: 180,
            seed: 42,
            brushes: Vec::new(),
        }
    }
}

impl DemandConfig {
    pub fn resolved_agent_scale(&self) -> u16 {
        if self.agent_scale > 0 {
            return self.agent_scale;
        }
        if self.population <= 150_000 {
            1
        } else if self.population <= 400_000 {
            2
        } else if self.population <= 1_000_000 {
            4
        } else {
            8
        }
    }
}

/// The trips of one day. Never changes, so simulations and the optimizer share it.
#[derive(Debug, Clone)]
pub struct DemandModel {
    pub config: DemandConfig,
    pub trips: TripTable,
    pub patterns: DemandPatterns,
    pub timings: Vec<StageTiming>,
}

/// Generates the trips of one day. The same world and configuration always give the same trips.
pub fn generate_demand(
    world: &CityWorld,
    config: &DemandConfig,
) -> Result<DemandModel, DemandError> {
    if config.population < 100 {
        return Err(DemandError::InvalidConfig(
            "population must be at least 100".into(),
        ));
    }
    let mut timings = Vec::new();
    let mut start = Instant::now();
    let mut finished = |stage: &str| {
        timings.push(StageTiming {
            stage: stage.into(),
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        });
        start = Instant::now();
    };

    let added: f32 = config
        .brushes
        .iter()
        .map(|b| b.added_residents.max(0.0))
        .sum();
    let base = config.population.saturating_sub(added as u32).max(1_000);
    let weights = compute_node_weights_for_population(world, &config.brushes, base)?;
    finished("demand_weights");
    let zones = zones::build_zones(world, &weights)?;
    finished("demand_h3_zones");
    let synthesis = trips::synthesize(world, &zones, config);
    finished("demand_od_synth");
    let patterns = patterns::extract(&zones, &synthesis, config.max_desire_lines);
    finished("demand_patterns");
    Ok(DemandModel {
        config: config.clone(),
        trips: synthesis.trips,
        patterns,
        timings,
    })
}

#[cfg(test)]
mod tests;
