//! Choice of a few distinct networks that show what more or less investment achieves.

use crate::config::{ObjectiveWeights, ParetoAlternative};
use crate::design::Candidate;
use crate::score::THRIFTY;
use econ_model::{pv_annuity_factor, ANNUAL_EQUIVALENT_DAYS};
use transit_model::TransitMode;

/// Benefit that every further dollar must at least bring. Far below 1, because transit is also
/// built for reasons that the benefits do not include.
const MIN_INCREMENTAL_BENEFIT: f64 = 0.1;
/// Social cost of a ton of CO₂.
const CO2_USD_PER_TON: f64 = 100.0;
/// Networks closer to each other than this in the space of investment and gains look the same.
const MIN_DISTANCE: f64 = 0.08;

/// Up to `count` networks that no other one beats in every respect, sorted by net cost.
pub(crate) fn select_alternatives(
    mut pool: Vec<Candidate>,
    weights: &ObjectiveWeights,
    count: usize,
) -> Vec<ParetoAlternative> {
    pool.retain(Candidate::is_valid);
    let undominated: Vec<bool> = pool
        .iter()
        .map(|c| !pool.iter().any(|other| other.gains.dominates(&c.gains)))
        .collect();
    let mut keep = undominated.into_iter();
    pool.retain(|_| keep.next() == Some(true));
    pool.sort_by(|a, b| net_cost(a).total_cmp(&net_cost(b)));
    let Some(best) = best_by(&pool, |c| Some(c.score(weights))) else {
        return Vec::new();
    };

    let worthwhile = worthwhile(&pool, best);
    let with_lines = |c: &Candidate, value: f64| (!c.network.lines.is_empty()).then_some(value);
    let of = |value: &dyn Fn(&Candidate) -> Option<f64>| {
        worthwhile
            .iter()
            .copied()
            .filter(|&i| value(&pool[i]).is_some())
            .max_by(|&a, &b| {
                value(&pool[a])
                    .unwrap_or(0.0)
                    .total_cmp(&value(&pool[b]).unwrap_or(0.0))
            })
    };
    let best_with_lines = of(&|c| with_lines(c, c.score(weights)));
    let thrifty = of(&|c| with_lines(c, c.score(&THRIFTY)));
    let most_riders = of(&|c| with_lines(c, c.gains.transit_share));

    let space = Space::new(&pool);
    let mut chosen: Vec<usize> = Vec::new();
    for anchor in [Some(best), best_with_lines, most_riders, thrifty]
        .into_iter()
        .flatten()
    {
        let distinct = space.distance(&chosen, anchor) >= MIN_DISTANCE;
        if chosen.len() < count.max(1) && distinct {
            chosen.push(anchor);
        }
    }
    while chosen.len() < count {
        let distance = |i: &usize| space.distance(&chosen, *i);
        let farthest = worthwhile
            .iter()
            .copied()
            .max_by(|a, b| distance(a).total_cmp(&distance(b)));
        match farthest {
            Some(i) if distance(&i) >= MIN_DISTANCE => chosen.push(i),
            _ => break,
        }
    }
    chosen.sort_unstable();

    let tier = |i: usize| match Some(i) {
        _ if pool[i].network.lines.is_empty() => "Status Quo",
        i if i == best_with_lines => "Search pick",
        i if i == most_riders => "Max Ridership",
        i if i == thrifty => "Low cost",
        _ => "Balanced",
    };
    let tiers: Vec<&str> = chosen.iter().map(|&i| tier(i)).collect();
    chosen
        .iter()
        .zip(tiers)
        .zip(1..)
        .map(|((&i, tier), id)| present(&pool[i], id, tier, weights))
        .collect()
}

fn net_cost(candidate: &Candidate) -> f64 {
    candidate.economics.npv_net_cost_m
}

fn best_by(pool: &[Candidate], value: impl Fn(&Candidate) -> Option<f64>) -> Option<usize> {
    let valued = pool
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((i, value(c)?)));
    valued.max_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

/// Steps on the ladder of rising cost, without those that hardly bring anything compared with
/// the step before. The best network by the user's weights always stays.
fn worthwhile(pool: &[Candidate], best: usize) -> Vec<usize> {
    let mut steps: Vec<usize> = Vec::new();
    for (i, candidate) in pool.iter().enumerate() {
        let enough = steps.last().is_none_or(|&previous| {
            let previous = &pool[previous];
            let extra_cost = net_cost(candidate) - net_cost(previous);
            let extra_benefit = benefit_m(candidate) - benefit_m(previous);
            extra_benefit >= MIN_INCREMENTAL_BENEFIT * extra_cost
        });
        if enough || i == best {
            steps.push(i);
        }
    }
    steps
}

/// Present value of the benefits for travellers and climate in million USD.
fn benefit_m(candidate: &Candidate) -> f64 {
    let economics = &candidate.economics;
    let annual_usd = candidate.metrics.daily_welfare_gain_usd * ANNUAL_EQUIVALENT_DAYS
        + economics.annual_co2_saved_tons * CO2_USD_PER_TON;
    annual_usd * pv_annuity_factor(economics.horizon_years, economics.discount_rate) / 1e6
}

/// Position of every network by investment and gains, each scaled to the range 0..=1.
struct Space(Vec<[f64; 6]>);

impl Space {
    fn new(pool: &[Candidate]) -> Self {
        let position = |c: &Candidate| {
            let [travel, share, cost, equity, co2] = c.gains.as_array();
            // Logarithmic, as the step from no to little investment matters more.
            let investment = (1.0 + c.economics.capex_total_m.max(0.0) / 50.0).ln();
            [investment, travel, share, cost, equity, co2]
        };
        let mut positions: Vec<[f64; 6]> = pool.iter().map(position).collect();
        for k in 0..6 {
            let values = || positions.iter().map(|p| p[k]);
            let low = values().fold(f64::INFINITY, f64::min);
            let range = (values().fold(f64::NEG_INFINITY, f64::max) - low).max(1e-9);
            positions
                .iter_mut()
                .for_each(|p| p[k] = (p[k] - low) / range);
        }
        Self(positions)
    }

    /// Distance from the closest of the chosen networks.
    fn distance(&self, chosen: &[usize], i: usize) -> f64 {
        let squares =
            |a: &[f64; 6], b: &[f64; 6]| a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f64>();
        let distances = chosen
            .iter()
            .map(|&c| (squares(&self.0[c], &self.0[i]) / 6.0).sqrt());
        distances.fold(f64::INFINITY, f64::min)
    }
}

fn present(
    candidate: &Candidate,
    id: u32,
    tier: &str,
    weights: &ObjectiveWeights,
) -> ParetoAlternative {
    let lines = &candidate.network.lines;
    let has = |mode| lines.iter().any(|line| line.mode == mode);
    let modes: Vec<&str> = [
        (TransitMode::Metro, "Metro"),
        (TransitMode::Tram, "Tram"),
        (TransitMode::Brt, "BRT"),
        (TransitMode::Bus, "Bus"),
    ]
    .into_iter()
    .filter_map(|(mode, name)| has(mode).then_some(name))
    .collect();
    let modes = if modes.is_empty() {
        "No lines".to_string()
    } else {
        modes.join(" + ")
    };
    ParetoAlternative {
        id,
        label: format!("{tier} · {modes}"),
        summary: format!(
            "{} lines · {:.1}% PT · {:.1}m avg · ${:.0}M CAPEX · ${:.0}M NPV",
            lines.len(),
            candidate.metrics.transit_share_pct,
            candidate.metrics.avg_travel_time_min,
            candidate.economics.capex_total_m,
            candidate.economics.npv_net_cost_m,
        ),
        score: candidate.score(weights),
        is_feasible: candidate.validation.error_count == 0,
        within_budget: candidate.economics.within_budget,
        network: candidate.network.clone(),
        fast_metrics: candidate.metrics.clone(),
        economics: candidate.economics.clone(),
        validation: candidate.validation.clone(),
        simulated: None,
    }
}
