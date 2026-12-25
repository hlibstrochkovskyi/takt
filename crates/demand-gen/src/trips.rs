//! The trips of all travellers on one day.

use crate::day_plan::{commuter_day, free_day, is_commuter, Day, Place, WorkingHours};
use crate::gateways::Gateways;
use crate::prng::{SplitMix64, Weighted};
use crate::zones::{Gravity, Zone};
use crate::DemandConfig;
use core_types::{AgentId, CityWorld, NodeId};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TripKind {
    HomeToWork = 0,
    WorkToErrand = 1,
    ErrandToWork = 2,
    WorkToHome = 3,
    /// Shopping, errands and leisure from home and back.
    Leisure = 4,
    ExternalInbound = 5,
    ExternalOutbound = 6,
}

#[derive(Debug, Clone, Copy)]
pub struct Trip {
    pub from: Place,
    pub to: Place,
    pub departure_s: u32,
    pub kind: TripKind,
}

/// All trips, one column per property.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TripTable {
    pub agent_id: Vec<AgentId>,
    pub origin_node: Vec<NodeId>,
    pub dest_node: Vec<NodeId>,
    pub origin_zone: Vec<u16>,
    pub dest_zone: Vec<u16>,
    /// Seconds since midnight.
    pub departure_s: Vec<u32>,
    pub kind: Vec<TripKind>,
    /// People that one simulated traveller stands for.
    pub agent_scale: u16,
}

impl TripTable {
    #[inline]
    pub fn len(&self) -> usize {
        self.origin_node.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.origin_node.is_empty()
    }

    fn push(&mut self, agent: AgentId, trip: &Trip) {
        self.agent_id.push(agent);
        self.origin_node.push(trip.from.node);
        self.dest_node.push(trip.to.node);
        self.origin_zone.push(trip.from.zone);
        self.dest_zone.push(trip.to.zone);
        self.departure_s.push(trip.departure_s);
        self.kind.push(trip.kind);
    }
}

/// The trips and, for each zone, how many people live and work there.
pub struct Synthesis {
    pub trips: TripTable,
    pub residents: Vec<u32>,
    pub jobs: Vec<u32>,
}

struct Person {
    home_zone: Option<u16>,
    work_zone: Option<u16>,
    day: Day,
}

struct City<'a> {
    zones: &'a [Zone],
    home_zones: Weighted<u16>,
    gravity: Gravity,
    gateways: Gateways,
}

/// Draws the day of every resident and of the commuters from outside, who come on top.
pub fn synthesize(world: &CityWorld, zones: &[Zone], config: &DemandConfig) -> Synthesis {
    let city = City {
        zones,
        home_zones: (0..)
            .zip(zones)
            .map(|(i, z)| (i, z.homes.total()))
            .collect(),
        gravity: Gravity::new(zones),
        gateways: Gateways::find(world, zones),
    };
    let scale = config.resolved_agent_scale();
    let residents = (config.population / scale as u32).max(100);
    let share = if city.gateways.entries.is_empty() {
        0.0
    } else {
        config.external_commuter_share.clamp(0.0, 0.45)
    };
    let external = (residents as f32 * share) as u32;
    let people: Vec<Option<Person>> = (0..residents + external)
        .into_par_iter()
        .map(|agent| {
            let mut rng = SplitMix64::derived(config.seed, agent as u64, 0xD3A4_0001);
            if agent < residents {
                city.resident(&mut rng)
            } else {
                city.external_commuter(&mut rng)
            }
        })
        .collect();

    let mut synthesis = Synthesis {
        trips: TripTable {
            agent_scale: scale,
            ..Default::default()
        },
        residents: vec![0; zones.len()],
        jobs: vec![0; zones.len()],
    };
    for (agent, person) in (0..).zip(people) {
        let Some(person) = person else { continue };
        if let Some(zone) = person.home_zone {
            synthesis.residents[zone as usize] += scale as u32;
        }
        if let Some(zone) = person.work_zone {
            synthesis.jobs[zone as usize] += scale as u32;
        }
        for trip in &person.day.trips {
            synthesis.trips.push(AgentId::new(agent), trip);
        }
    }
    synthesis
}

impl City<'_> {
    fn resident(&self, rng: &mut SplitMix64) -> Option<Person> {
        let zone = self.home_zones.draw(rng)?;
        let home = Place {
            zone,
            node: self.zones[zone as usize].homes.draw(rng)?,
        };
        let errand_near = |rng: &mut SplitMix64, from: Place| {
            let zone = self.gravity.errands[from.zone as usize].draw(rng)?;
            let node = self.zones[zone as usize].errands.draw(rng)?;
            Some(Place { node, zone })
        };
        let work = if is_commuter(rng) {
            self.workplace(rng, zone)
        } else {
            None
        };
        Some(Person {
            home_zone: Some(zone),
            work_zone: work.map(|w| w.zone),
            day: match work {
                Some(work) => commuter_day(rng, home, work, errand_near),
                None => free_day(rng, home, errand_near),
            },
        })
    }

    fn workplace(&self, rng: &mut SplitMix64, home_zone: u16) -> Option<Place> {
        let zone = self.gravity.jobs[home_zone as usize].draw(rng)?;
        let node = self.zones[zone as usize].jobs.draw(rng)?;
        Some(Place { node, zone })
    }

    /// Enters by car in the morning and leaves by the same road.
    fn external_commuter(&self, rng: &mut SplitMix64) -> Option<Person> {
        let gateway = self.gateways.entries.draw(rng)?;
        let reachable = |place: &Place| {
            self.gateways.in_core[place.node.as_usize()]
                && place.node != gateway.entry
                && place.node != gateway.exit
        };
        let work = (0..64).find_map(|_| {
            self.workplace(rng, gateway.entry_zone)
                .filter(|place| reachable(place))
        });
        let work = work.or_else(|| {
            // Most jobs may be in places without car access.
            let all = (0..).zip(self.zones).flat_map(|(zone, z)| {
                z.jobs
                    .iter()
                    .map(move |(node, weight)| (Place { node, zone }, weight))
            });
            all.filter(|(place, _)| reachable(place))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(place, _)| place)
        })?;
        let hours = WorkingHours::draw(rng);
        let mut day = Day::starting_at(Place {
            node: gateway.entry,
            zone: gateway.entry_zone,
        });
        day.go(work, hours.start_s, TripKind::ExternalInbound);
        let exit = Place {
            node: gateway.exit,
            zone: gateway.exit_zone,
        };
        day.go(exit, hours.end_s, TripKind::ExternalOutbound);
        Some(Person {
            home_zone: None,
            work_zone: Some(work.zone),
            day,
        })
    }
}
