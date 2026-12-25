use crate::common::cost::{agent_vot_class, ParkingDensityGrid, VOT_CLASS_MULTS};
use core_types::CityWorld;
use demand_gen::{DemandModel, SplitMix64, TripKind};
use rayon::prelude::*;

/// Share of residents who consider cycling an everyday option.
const BIKE_AVAILABILITY: f32 = 0.42;

/// Stable properties of one traveller, shared by the full simulation and the fast evaluator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentTraits {
    /// Enters the city by car from outside, so walking or cycling the whole way is not an option.
    pub external: bool,
    pub has_car: bool,
    pub has_bike: bool,
    pub vot_class: u8,
}

impl AgentTraits {
    pub fn vot_mult(&self) -> f32 {
        VOT_CLASS_MULTS[self.vot_class as usize]
    }

    /// Traits by agent id. Car ownership falls with the building density around the home.
    pub fn derive(
        world: &CityWorld,
        demand: &DemandModel,
        parking: &ParkingDensityGrid,
        seed: u64,
    ) -> Vec<Self> {
        let trips = &demand.trips;
        let agents = trips.agent_id.iter().map(|a| a.as_usize() + 1).max();
        let mut first_trip = vec![None; agents.unwrap_or(0)];
        for (ti, agent) in trips.agent_id.iter().enumerate() {
            first_trip[agent.as_usize()].get_or_insert(ti);
        }
        first_trip
            .into_par_iter()
            .enumerate()
            .map(|(agent, first)| {
                let vot_class = agent_vot_class(seed, agent) as u8;
                let external = first.is_some_and(|ti| {
                    matches!(
                        trips.kind[ti],
                        TripKind::ExternalInbound | TripKind::ExternalOutbound
                    )
                });
                let Some(ti) = first.filter(|_| !external) else {
                    return Self {
                        external,
                        has_car: true,
                        has_bike: false,
                        vot_class,
                    };
                };
                let home = world.graph.node_xy[trips.origin_node[ti].as_usize()];
                let draw = |stream| SplitMix64::derived(seed, agent as u64, stream).next_f32();
                Self {
                    external,
                    has_car: draw(0xCA40_0001) < parking.car_availability(home),
                    has_bike: draw(0xB1CE_0001) < BIKE_AVAILABILITY,
                    vot_class,
                }
            })
            .collect()
    }
}
