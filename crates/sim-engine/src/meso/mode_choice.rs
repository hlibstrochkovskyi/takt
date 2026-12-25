use super::tours::{Leg, Schedule, Tour};
use crate::common::{
    bike_generalized_cost_min, car_generalized_cost_with_parking_vot_min,
    nested_logit_choose_4mode, transit_generalized_cost_vot_min, walk_generalized_cost_min,
    AgentTraits, SimConfig, TravelMode,
};
use demand_gen::SplitMix64;
use rayon::prelude::*;

/// Travel options of the legs in the current iteration, indexed like `Schedule::legs`.
pub(crate) struct LegOptions<'a> {
    pub car_s: &'a [Option<f32>],
    /// Cost of driving earlier or later than preferred.
    pub schedule_delay_min: &'a [f32],
    /// Perceived seconds by transit.
    pub transit_s: &'a (dyn Fn(usize) -> Option<f32> + Sync),
}

/// Mean cost per leg of a complete tour by main mode in minutes. `None` if the mode cannot
/// serve every leg.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TourCosts {
    pub car: Option<f32>,
    pub walk: Option<f32>,
    pub transit: Option<f32>,
    pub bike: Option<f32>,
}

/// Perceived cost of a leg by transit, or on foot where that is better or the only way.
/// Travellers on a transit tour have no private vehicle with them.
pub(crate) fn transit_leg_cost_min(
    leg: &Leg,
    transit_s: Option<f32>,
    agent: &AgentTraits,
    config: &SimConfig,
) -> Option<(f32, TravelMode)> {
    let transit = transit_s.map(|s| {
        let cost = transit_generalized_cost_vot_min(s, agent.vot_mult(), config);
        (cost, TravelMode::Transit)
    });
    let walk = leg
        .walk_s
        .map(|s| (walk_generalized_cost_min(s, config), TravelMode::Walk));
    match (transit, walk) {
        (Some(t), Some(w)) => Some(if w.0 < t.0 { w } else { t }),
        (t, w) => t.or(w),
    }
}

impl TourCosts {
    /// Costs are averaged per leg, so the logit scale, which is calibrated on trips, applies to
    /// tours of any length.
    pub fn of(schedule: &Schedule, config: &SimConfig, tour: &Tour, options: &LegOptions) -> Self {
        let agent = &schedule.traits[tour.agent as usize];
        let vot = agent.vot_mult();
        let no_car_min = if agent.has_car {
            0.0
        } else {
            config.car_unavailable_penalty_s.max(0.0) / 60.0
        };
        let mut sum = Self {
            car: Some(0.0),
            walk: Some(0.0),
            transit: Some(0.0),
            bike: Some(0.0),
        };
        let mut rides = false;
        let add = |sum: &mut Option<f32>, cost: Option<f32>| {
            *sum = sum.zip(cost).map(|(sum, cost)| sum + cost);
        };
        for i in tour.range() {
            let leg = &schedule.legs[i];
            let delay_min = options.schedule_delay_min.get(i).copied().unwrap_or(0.0);
            let drive = options.car_s[i].map(|s| {
                car_generalized_cost_with_parking_vot_min(s, leg.parking_s, vot, config)
                    + leg.cordon_min / vot
                    + no_car_min
                    + delay_min
            });
            add(&mut sum.car, drive);
            add(
                &mut sum.walk,
                leg.walk_s.map(|s| walk_generalized_cost_min(s, config)),
            );
            add(
                &mut sum.bike,
                leg.bike_s.map(|s| bike_generalized_cost_min(s, config)),
            );
            let transit = transit_leg_cost_min(leg, (options.transit_s)(i), agent, config);
            rides |= transit.is_some_and(|(_, mode)| mode == TravelMode::Transit);
            add(&mut sum.transit, transit.map(|(cost, _)| cost));
        }
        let mean = |sum: Option<f32>| sum.map(|s| s / tour.legs.len() as f32);
        Self {
            car: mean(sum.car),
            walk: mean(sum.walk),
            // Walking all legs is not a transit tour.
            transit: mean(sum.transit).filter(|_| rides),
            bike: mean(sum.bike),
        }
    }
}

/// Chooses one main mode per selected tour. The random draw belongs to the tour, not to the
/// iteration: a traveller only changes mode when the costs change. Returns `None` for tours that
/// were not selected or that no mode can serve.
pub(super) fn choose_modes(
    schedule: &Schedule,
    config: &SimConfig,
    replan: &[bool],
    options: &LegOptions,
) -> Vec<Option<TravelMode>> {
    schedule
        .tours
        .par_iter()
        .enumerate()
        .map(|(t, tour)| {
            if !replan[t] {
                return None;
            }
            let cost = TourCosts::of(schedule, config, tour, options);
            nested_logit_choose_4mode(
                cost.car,
                cost.walk,
                cost.transit,
                cost.bike,
                config.mnl_theta_per_min,
                config.active_nest_mu,
                SplitMix64::derived(config.seed, t as u64, 0xABCD_0000).next_f32(),
            )
        })
        .collect()
}
