pub mod building_weights;
pub mod error;
pub mod od_model;
pub mod patterns;
pub mod prng;

pub use building_weights::{
    compute_node_weights, compute_node_weights_for_population, estimate_realistic_population,
    DemandBrush, NodeActivityWeights,
};
pub use error::DemandError;
pub use od_model::{choose_h3_resolution, H3Zone, TripKind, TripTable};
pub use patterns::{DemandPatterns, DesireLine, H3ZoneSummary};
pub use prng::SplitMix64;

use core_types::{CityWorld, StageTiming};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemandConfig {
    /// Target total human population represented in the city zone (e.g. 50_000 .. 1_000_000).
    pub population: u32,
    /// Optional agent scaling factor (`0` = auto: 1:1 up to 150k, 1:2 up to 400k, 1:4 up to 1M).
    pub agent_scale: u16,
    /// Share of commuters entering/exiting via external boundary gateways (`0.0..=0.45`).
    pub external_commuter_share: f32,
    /// Maximum number of top Desire Lines exported for visualization & corridor seeding.
    pub max_desire_lines: usize,
    /// Deterministic PRNG seed.
    pub seed: u64,
    /// Interactive regional demand overrides.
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

/// Immutable synthesized demand snapshot shared lock-free across simulations & optimization.
#[derive(Debug, Clone)]
pub struct DemandModel {
    pub config: DemandConfig,
    pub trips: TripTable,
    pub patterns: DemandPatterns,
    pub timings: Vec<StageTiming>,
}

/// Runs the complete deterministic demand generation pipeline on an immutable `CityWorld`.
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

    let t0 = Instant::now();
    let added_res: u32 = config
        .brushes
        .iter()
        .map(|b| b.added_residents.max(0.0).round() as u32)
        .fold(0u32, |acc, v| acc.saturating_add(v));
    let base_pop = config.population.saturating_sub(added_res).max(1_000);
    let weights = compute_node_weights_for_population(world, &config.brushes, base_pop)?;
    timings.push(StageTiming {
        stage: "demand_weights".into(),
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
    });

    let t1 = Instant::now();
    let res = choose_h3_resolution(world.meta.area_km2);
    let zones = od_model::build_h3_zones(world, &weights, res)?;
    timings.push(StageTiming {
        stage: "demand_h3_zones".into(),
        duration_ms: t1.elapsed().as_secs_f64() * 1000.0,
    });

    let t2 = Instant::now();
    let scale = config.resolved_agent_scale();
    let (trips, zone_residents, zone_jobs) = od_model::synthesize_trips(
        world,
        &zones,
        config.population,
        scale,
        config.external_commuter_share,
        config.seed,
    )?;
    timings.push(StageTiming {
        stage: "demand_od_synth".into(),
        duration_ms: t2.elapsed().as_secs_f64() * 1000.0,
    });

    let t3 = Instant::now();
    let patterns = patterns::extract_demand_patterns(
        &zones,
        &trips,
        &zone_residents,
        &zone_jobs,
        config.max_desire_lines,
    );
    timings.push(StageTiming {
        stage: "demand_patterns".into(),
        duration_ms: t3.elapsed().as_secs_f64() * 1000.0,
    });

    Ok(DemandModel {
        config: config.clone(),
        trips,
        patterns,
        timings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;

    #[test]
    fn demand_generation_is_bit_deterministic_and_extracts_corridors() {
        let city = build_grid_city(8, 250.0);
        let cfg = DemandConfig {
            population: 12_000,
            agent_scale: 1,
            external_commuter_share: 0.15,
            max_desire_lines: 50,
            seed: 1337,
            brushes: Vec::new(),
        };

        let d1 = generate_demand(&city, &cfg).unwrap();
        let d2 = generate_demand(&city, &cfg).unwrap();

        assert!(d1.trips.len() > 15_000);
        assert_eq!(d1.trips.origin_node, d2.trips.origin_node);
        assert_eq!(d1.trips.dest_node, d2.trips.dest_node);
        assert_eq!(d1.trips.departure_s, d2.trips.departure_s);
        assert!(!d1.patterns.zones.is_empty());
        assert!(!d1.patterns.top_desire_lines.is_empty());
        // Verify desire lines are strictly sorted descending by daily_trips
        for w in d1.patterns.top_desire_lines.windows(2) {
            assert!(w[0].daily_trips >= w[1].daily_trips);
        }
    }

    #[test]
    fn realistic_population_estimator_is_bounded_and_rounded() {
        let mut city = build_grid_city(8, 250.0);
        let est = estimate_realistic_population(&city);
        assert!(
            est >= 5_000 && est <= 2_000_000,
            "unexpected pop estimate {est}"
        );
        assert_eq!(
            est % 5_000,
            0,
            "population estimate must be rounded to 5k steps"
        );

        // Regression: tiny (<0.3125 km²) and huge (>400 km²) areas must NEVER panic in clamp!
        city.meta.area_km2 = 0.1;
        let tiny = estimate_realistic_population(&city);
        assert_eq!(tiny, 5_000);
        city.meta.area_km2 = 500.0;
        let huge = estimate_realistic_population(&city);
        assert!(huge >= 5_000 && huge <= 2_000_000);
    }
}

#[test]
fn external_commuters_avoid_disconnected_portals_in_both_directions() {
    let mut city = core_types::synthetic::build_grid_city(8, 250.);
    let bad = city.gateways[0].node;
    city.gateways[0].inflow_weight = 1e7;
    for e in 0..city.graph.num_edges() {
        if city.graph.edge_sources[e] == bad || city.graph.edge_targets[e] == bad {
            city.graph.edge_access[e] = core_types::AccessMask::WALK;
        }
    }
    let demand = generate_demand(
        &city,
        &DemandConfig {
            population: 5000,
            agent_scale: 1,
            external_commuter_share: 0.2,
            ..Default::default()
        },
    )
    .unwrap();
    let trips = &demand.trips;
    let mut n = 0;
    for (i, k) in trips.kind.iter().enumerate() {
        if matches!(k, TripKind::ExternalInbound | TripKind::ExternalOutbound) {
            assert_ne!(trips.origin_node[i], bad);
            assert_ne!(trips.dest_node[i], bad);
            n += 1;
        }
    }
    assert_eq!(n, 2000);
}
