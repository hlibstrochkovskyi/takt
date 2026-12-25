use super::router_cache::{ActiveMode, SimRouterCache};
use crate::common::{car_cordon_toll_min, AgentTraits, ParkingDensityGrid, SimConfig};
use core_types::{CityWorld, NodeId};
use demand_gen::DemandModel;
use rayon::prelude::*;
use std::ops::Range;

/// One trip with everything about it that does not change between iterations.
#[derive(Clone)]
pub(crate) struct Leg {
    /// Index into `demand.trips`.
    pub trip: u32,
    pub tour: u32,
    pub origin: NodeId,
    pub dest: NodeId,
    /// Preferred departure.
    pub departure_s: u32,
    /// Parking search, walk from the car and ticket at the destination.
    pub parking_s: f32,
    pub cordon_min: f32,
    /// Walking and riding times, `None` if too far or impossible for this traveller.
    pub walk_s: Option<f32>,
    pub bike_s: Option<f32>,
}

/// A round trip from home (or from the city boundary) with one main mode.
pub(crate) struct Tour {
    pub agent: u32,
    pub legs: Range<u32>,
}

impl Tour {
    pub fn range(&self) -> Range<usize> {
        self.legs.start as usize..self.legs.end as usize
    }
}

/// All trips, sorted by traveller and time and grouped into tours.
pub(crate) struct Schedule {
    pub legs: Vec<Leg>,
    pub tours: Vec<Tour>,
    /// Leg range of each traveller who makes trips.
    pub agents: Vec<Range<usize>>,
    pub traits: Vec<AgentTraits>,
}

impl Schedule {
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        config: &SimConfig,
        cache: &SimRouterCache,
        parking: &ParkingDensityGrid,
    ) -> Self {
        let trips = &demand.trips;
        let traits = AgentTraits::derive(world, demand, parking, config.seed);
        let mut order: Vec<u32> = (0..trips.len() as u32).collect();
        order.par_sort_unstable_by_key(|&t| {
            let t = t as usize;
            (trips.agent_id[t], trips.departure_s[t], t)
        });

        let mut tours: Vec<Tour> = Vec::new();
        let mut agents: Vec<Range<usize>> = Vec::new();
        let mut tour_of = Vec::with_capacity(order.len());
        for (i, &t) in order.iter().enumerate() {
            let agent = trips.agent_id[t as usize].0;
            let new_agent = tours.last().is_none_or(|tour| tour.agent != agent);
            let back_home = tours.last().is_some_and(|tour| {
                let start = order[tour.legs.start as usize] as usize;
                trips.dest_node[order[i - 1] as usize] == trips.origin_node[start]
            });
            if new_agent {
                agents.push(i..i);
            }
            if new_agent || back_home {
                tours.push(Tour {
                    agent,
                    legs: i as u32..i as u32,
                });
            }
            if let (Some(tour), Some(agent)) = (tours.last_mut(), agents.last_mut()) {
                tour.legs.end = i as u32 + 1;
                agent.end = i + 1;
            }
            tour_of.push(tours.len() as u32 - 1);
        }

        let xy = |node: NodeId| world.graph.node_xy[node.as_usize()];
        let ends = |t: u32| (trips.origin_node[t as usize], trips.dest_node[t as usize]);
        let pairs_within = |max_m: f32, eligible: &dyn Fn(&AgentTraits) -> bool| {
            order
                .iter()
                .filter(|&&t| eligible(&traits[trips.agent_id[t as usize].as_usize()]))
                .map(|&t| ends(t))
                .filter(|&(o, d)| xy(o).distance_to(xy(d)) <= max_m)
                .map(|(o, d)| (o.0, d.0))
                .collect::<Vec<_>>()
        };
        let walkers = |a: &AgentTraits| !a.external;
        let cyclists = |a: &AgentTraits| a.has_bike;
        let walk = cache.active_times(
            ActiveMode::Walk,
            &pairs_within(config.max_walk_dist_m, &walkers),
        );
        let bike = cache.active_times(
            ActiveMode::Bike,
            &pairs_within(config.max_bike_dist_m, &cyclists),
        );

        let legs = order
            .par_iter()
            .zip(tour_of)
            .map(|(&t, tour)| {
                let (origin, dest) = ends(t);
                let agent = &traits[trips.agent_id[t as usize].as_usize()];
                let pair = (origin.0, dest.0);
                let time = |solved: &std::collections::HashMap<_, Option<f32>>, ok: bool| {
                    solved.get(&pair).copied().flatten().filter(|_| ok)
                };
                Leg {
                    trip: t,
                    tour,
                    origin,
                    dest,
                    departure_s: trips.departure_s[t as usize],
                    parking_s: parking.overhead_s(xy(dest), config.car_parking_overhead_s),
                    cordon_min: car_cordon_toll_min(xy(origin), xy(dest), config),
                    walk_s: time(&walk, walkers(agent)),
                    bike_s: time(&bike, cyclists(agent)),
                }
            })
            .collect();
        Self {
            legs,
            tours,
            agents,
            traits,
        }
    }

    /// The complete days of every `stride`-th traveller.
    pub fn sample(&self, stride: usize) -> Self {
        let mut sample = Self {
            legs: Vec::new(),
            tours: Vec::new(),
            agents: Vec::new(),
            traits: self.traits.clone(),
        };
        for range in self.agents.iter().step_by(stride.max(1)) {
            let first = sample.legs.len();
            for leg in &self.legs[range.clone()] {
                let tour = &self.tours[leg.tour as usize];
                let i = sample.legs.len() as u32;
                if self.legs[tour.legs.start as usize].trip == leg.trip {
                    sample.tours.push(Tour {
                        agent: tour.agent,
                        legs: i..i + tour.legs.len() as u32,
                    });
                }
                sample.legs.push(Leg {
                    tour: sample.tours.len() as u32 - 1,
                    ..leg.clone()
                });
            }
            sample.agents.push(first..sample.legs.len());
        }
        sample
    }

    pub fn agent_of(&self, leg: &Leg) -> &AgentTraits {
        &self.traits[self.tours[leg.tour as usize].agent as usize]
    }

    /// True for the first / last leg of a tour, i.e. those that start / end at home.
    pub fn is_first(&self, i: usize) -> bool {
        self.tours[self.legs[i].tour as usize].legs.start as usize == i
    }

    pub fn is_last(&self, i: usize) -> bool {
        self.tours[self.legs[i].tour as usize].legs.end as usize == i + 1
    }
}
