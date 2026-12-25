//! What a network is worth.

use crate::config::ObjectiveWeights;
use econ_model::{pv_annuity_factor, EconomicsSummary, ANNUAL_EQUIVALENT_DAYS, CAR_CO2_KG_PER_VKT};
use sim_engine::FastEvalMetrics;
use transit_model::ValidationReport;

/// Improvements over the city without transit, in percent. Benefits for travellers and costs are
/// both relative to the value of all time spent travelling, so with equal weights a dollar counts
/// the same on either side.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Gains {
    /// Consumer surplus: time, comfort and money saved by all travellers.
    pub travel: f64,
    /// Share of trips by transit.
    pub transit_share: f64,
    /// Annual cost after fares, negative because it is not an improvement.
    pub cost: f64,
    /// Reduction of the travel cost that the worst-off tenth exceeds.
    pub equity: f64,
    /// Reduction of the emissions of cars, less those of the transit vehicles.
    pub co2: f64,
}

/// Benefits for travellers alone, with costs counting three times as much.
pub(crate) const THRIFTY: ObjectiveWeights = ObjectiveWeights {
    travel_time: 1.0,
    transit_share: 0.0,
    npv_cost: 3.0,
    equity_p90: 0.0,
    co2_reduction: 0.0,
};

impl Gains {
    pub fn of(
        metrics: &FastEvalMetrics,
        economics: &EconomicsSummary,
        baseline: &FastEvalMetrics,
        usd_per_min: f64,
    ) -> Self {
        let percent = |value: f64, whole: f64| {
            if whole > 0.0 {
                100.0 * value / whole
            } else {
                0.0
            }
        };
        let daily_travel_usd =
            baseline.total_trips * baseline.avg_travel_time_min as f64 * usd_per_min;
        let annuity = pv_annuity_factor(economics.horizon_years, economics.discount_rate);
        let daily_cost_usd = economics.npv_net_cost_m * 1e6 / annuity / ANNUAL_EQUIVALENT_DAYS;
        let car_co2_tons =
            baseline.car_vkt_km * ANNUAL_EQUIVALENT_DAYS * CAR_CO2_KG_PER_VKT / 1000.0;
        let p90 = baseline.p90_logsum_cost_min as f64;
        Self {
            travel: percent(metrics.daily_welfare_gain_usd, daily_travel_usd),
            transit_share: metrics.transit_share_pct as f64,
            cost: -percent(daily_cost_usd, daily_travel_usd),
            equity: percent(p90 - metrics.p90_logsum_cost_min as f64, p90),
            co2: percent(economics.annual_co2_saved_tons, car_co2_tons),
        }
    }

    pub fn score(&self, weights: &ObjectiveWeights) -> f64 {
        let w = weights.normalized();
        w.travel_time * self.travel
            + w.transit_share * self.transit_share
            + w.npv_cost * self.cost
            + w.equity_p90 * self.equity
            + w.co2_reduction * self.co2
    }

    pub fn as_array(&self) -> [f64; 5] {
        [
            self.travel,
            self.transit_share,
            self.cost,
            self.equity,
            self.co2,
        ]
    }

    /// At least as good in every respect and better in one.
    pub fn dominates(&self, other: &Self) -> bool {
        const SAME: f64 = 1e-6;
        let pairs = || self.as_array().into_iter().zip(other.as_array());
        pairs().all(|(a, b)| a >= b - SAME) && pairs().any(|(a, b)| a > b + SAME)
    }
}

/// Deduction that puts networks which break rules or the budget behind all others, and those that
/// break them least first.
pub(crate) fn penalty(validation: &ValidationReport, economics: &EconomicsSummary) -> f64 {
    const RULE_BROKEN: f64 = 1000.0;
    const PER_ERROR: f64 = 100.0;
    /// Warnings have no effect in the model but make construction harder.
    const PER_WARNING: f64 = 0.03;
    let mut penalty = PER_WARNING * validation.warning_count as f64;
    if validation.error_count > 0 {
        penalty += RULE_BROKEN + PER_ERROR * validation.error_count as f64;
    }
    if !economics.within_budget {
        let over = |used_pct: f64| (used_pct - 100.0).max(0.0);
        penalty += RULE_BROKEN
            + over(economics.capex_utilization_pct)
            + over(economics.opex_utilization_pct);
    }
    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline() -> FastEvalMetrics {
        FastEvalMetrics {
            total_trips: 100_000.0,
            avg_travel_time_min: 20.0,
            p90_logsum_cost_min: 50.0,
            car_vkt_km: 200_000.0,
            ..Default::default()
        }
    }

    #[test]
    fn benefits_that_equal_the_costs_cancel_out() {
        let annuity = pv_annuity_factor(25, 0.04);
        let economics = EconomicsSummary {
            horizon_years: 25,
            discount_rate: 0.04,
            npv_net_cost_m: 10_000.0 * ANNUAL_EQUIVALENT_DAYS * annuity / 1e6,
            ..Default::default()
        };
        let metrics = FastEvalMetrics {
            daily_welfare_gain_usd: 10_000.0,
            p90_logsum_cost_min: 50.0,
            ..Default::default()
        };
        let gains = Gains::of(&metrics, &economics, &baseline(), 0.5);
        // 10,000 of 100,000 trips × 20 min × $0.5.
        assert!((gains.travel - 1.0).abs() < 1e-9);
        let weights = ObjectiveWeights {
            travel_time: 1.0,
            npv_cost: 1.0,
            transit_share: 0.0,
            equity_p90: 0.0,
            co2_reduction: 0.0,
        };
        assert!(gains.score(&weights).abs() < 1e-9);
    }

    #[test]
    fn a_network_beyond_the_budget_ranks_behind_all_others() {
        let valid = ValidationReport::default();
        let within = EconomicsSummary {
            within_budget: true,
            ..Default::default()
        };
        let over = |pct: f64| EconomicsSummary {
            capex_utilization_pct: pct,
            ..Default::default()
        };
        assert_eq!(penalty(&valid, &within), 0.0);
        assert!(penalty(&valid, &over(120.0)) < penalty(&valid, &over(300.0)));
        assert!(penalty(&valid, &over(101.0)) >= 1000.0);
    }
}
