use crate::config::{ObjectiveWeights, ParetoAlternative};
use core_types::CityWorld;
use econ_model::EconomicsSummary;
use sim_engine::FastEvalMetrics;
use transit_model::{TransitNetwork, ValidationReport};

/// Internal evaluated candidate before final Pareto curation.
#[derive(Debug, Clone)]
pub struct EvaluatedCandidate {
    pub network: TransitNetwork,
    pub fast_metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub score: f64,
}

impl EvaluatedCandidate {
    /// Full 5-objective minimization vector aligned with `ObjectiveWeights`:
    ///   0: Signed Net NPV Cost ($M) — lower is better (preserves profitable negative NPV!)
    ///   1: Average Travel Time (min) — lower is better
    ///   2: Negative Transit Share (-%) — lower is better
    ///   3: P90 Travel Time (min, spatial equity) — lower is better
    ///   4: Negative Annual CO2 Saved (-tons/yr) — lower is better
    #[inline]
    pub fn pareto_objectives(&self) -> [f64; 5] {
        [
            self.economics.npv_net_cost_m,
            self.fast_metrics.avg_travel_time_min as f64,
            -(self.fast_metrics.transit_share_pct as f64),
            self.fast_metrics.p90_travel_time_min as f64,
            -self.economics.annual_co2_saved_tons,
        ]
    }
}

/// Computes a smooth scalarized composite score (higher is better) aligned with user `ObjectiveWeights`.
pub fn compute_weighted_score(
    metrics: &FastEvalMetrics,
    econ: &EconomicsSummary,
    validation: &ValidationReport,
    weights: ObjectiveWeights,
    baseline_avg_time_min: f32,
) -> f64 {
    let w = weights.normalized();
    let base_t = baseline_avg_time_min.max(5.0) as f64;

    let time_gain = ((base_t - (metrics.avg_travel_time_min as f64)) / base_t) * 100.0;
    // Exact Williams/McFadden Nested Logit Consumer Surplus gain (generalized minutes/trip as % of baseline)
    let welfare_gain = ((metrics.welfare_gain_min as f64) / base_t) * 100.0;
    let combined_mobility = 0.55 * time_gain + 0.45 * welfare_gain;
    let p90_score =
        ((base_t * 1.8 - (metrics.p90_travel_time_min as f64)) / (base_t * 1.8)) * 100.0;
    let pt_share = metrics.transit_share_pct as f64;
    // Linear + gently curved cost penalty so cost discipline never vanishes at high CAPEX
    let signed_npv = econ.npv_net_cost_m;
    let cost_pen = if signed_npv >= 0.0 {
        signed_npv * 0.035 + (signed_npv / 30.0).ln_1p() * 10.0
    } else {
        signed_npv * 0.02
    };
    let co2_gain = (econ.annual_co2_saved_tons / 1000.0).clamp(-30.0, 80.0);

    let mut score = w.travel_time * combined_mobility
        + w.transit_share * pt_share
        + w.equity_p90 * p90_score
        + w.co2_reduction * co2_gain
        - w.npv_cost * cost_pen;

    // Operational penalty for severe crowding / denied boardings
    if metrics.peak_crowding_ratio > 1.05 {
        score -= ((metrics.peak_crowding_ratio - 1.05) as f64).min(2.5) * 14.0;
    }

    // Hard engineering & budget feasibility penalties so valid networks ALWAYS outrank invalid ones
    if validation.error_count > 0 {
        score -= 500.0 + (validation.error_count as f64) * 150.0;
    }
    // Engineering-cleanliness penalty for soft warnings (sharp curves, narrow roads, spacing)
    if validation.warning_count > 0 {
        score -= (validation.warning_count as f64) * 1.35;
    }
    if !econ.within_budget {
        let over_c = (econ.capex_utilization_pct - 100.0).max(0.0);
        let over_o = (econ.opex_utilization_pct - 100.0).max(0.0);
        score -= 400.0 + (over_c + over_o) * 2.5;
    }

    score
}

fn dominates(a: &[f64; 5], b: &[f64; 5]) -> bool {
    let mut strictly_better = false;
    for k in 0..5 {
        if a[k] > b[k] + 1e-6 {
            return false;
        }
        if a[k] < b[k] - 1e-6 {
            strictly_better = true;
        }
    }
    strictly_better
}

/// Penalizes severe mode-to-demand mismatches on *proposed* lines using scale-invariant physical
/// boarding intensity (`pax/km/day`) and peak load utilization across ALL 4 modes (preventing
/// ghost heavy rail in mid-size cities and empty hyper-frequency surface routes burning OPEX/CO2),
/// while leaving locked/user lines untouched and scaling down gracefully on tiny synthetic cities.
pub fn ghost_rail_penalty(
    world: &CityWorld,
    network: &TransitNetwork,
    metrics: &FastEvalMetrics,
) -> f64 {
    if metrics.total_trips < 20_000.0 {
        return 0.0;
    }
    // Smooth urban-scale ramp from small test grids (40k trips) to real cities (>= 250k trips).
    let urban_ramp = ((metrics.total_trips - 40_000.0) / 210_000.0).clamp(0.0, 1.0);
    let min_metro_riders = (metrics.total_trips * 0.035).clamp(2_500.0, 22_000.0);
    let min_metro_pax_per_km = 2_400.0 * urban_ramp;
    let min_medium_riders = (metrics.total_trips * 0.0045).clamp(600.0, 3_500.0);
    let min_medium_pax_per_km = 520.0 * urban_ramp;
    let min_bus_riders = (metrics.total_trips * 0.0012).clamp(250.0, 900.0);
    let mut pen = 0.0f64;
    for (li, line) in network.lines.iter().enumerate() {
        if line.lock_state != transit_model::LockState::Proposed {
            continue;
        }
        let lr = metrics.line_ridership.get(li);
        let boardings = lr.map(|r| r.daily_boardings as f64).unwrap_or(0.0);
        let load = lr.map(|r| r.peak_load_factor as f64).unwrap_or(0.0);
        let hw = line.service.peak_headway_s;
        // Exact routed/profile physical one-way length (matches Stage C & economics!)
        let raw_len_m = line.one_way_length_m(world, &network.stops) as f64;
        let len_km = if raw_len_m > 1.0 {
            (raw_len_m * 0.001).max(1.0)
        } else {
            0.0
        };
        match line.mode {
            transit_model::TransitMode::Metro => {
                let target_riders = if len_km > 0.0 {
                    min_metro_riders.max(min_metro_pax_per_km * len_km)
                } else {
                    min_metro_riders
                };
                if boardings < target_riders {
                    let short = (target_riders - boardings) / target_riders;
                    pen += 34.0 * short * short + 16.0 * short;
                }
                // Empty hyper-frequency guard: running 950-seat metro trains every 2-5.5 min at <16%
                // peak load wastes fleet CAPEX, OPEX, and traction CO2 for trivial wait-time gain.
                if hw < 360 && load < 0.16 - 1e-5 {
                    let over_freq = (360 - hw) as f64 / 240.0;
                    let empty_frac = (0.16 - load).max(0.0) / 0.16;
                    pen += 16.0 * over_freq * empty_frac;
                }
            }
            transit_model::TransitMode::Tram | transit_model::TransitMode::Brt => {
                let target_riders = if len_km > 0.0 {
                    min_medium_riders.max(min_medium_pax_per_km * len_km)
                } else {
                    min_medium_riders
                };
                if boardings < target_riders {
                    let short = (target_riders - boardings) / target_riders;
                    pen += 6.5 * short * short + 2.5 * short;
                }
                if hw < 300 && load < 0.18 - 1e-5 {
                    let over_freq = (300 - hw) as f64 / 180.0;
                    let empty_frac = (0.18 - load).max(0.0) / 0.18;
                    pen += 7.0 * over_freq * empty_frac;
                }
            }
            transit_model::TransitMode::Bus => {
                if metrics.total_trips >= 40_000.0 && boardings < min_bus_riders {
                    let short = (min_bus_riders - boardings) / min_bus_riders;
                    pen += 6.5 * short * short + 2.5 * short;
                }
                if metrics.total_trips >= 40_000.0 && hw < 300 && load < 0.18 - 1e-5 {
                    let over_freq = (300 - hw) as f64 / 180.0;
                    let empty_frac = (0.18 - load).max(0.0) / 0.18;
                    pen += 4.5 * over_freq * empty_frac;
                }
            }
        }
    }
    pen
}

/// Computes normalized NSGA-II crowding distance across all 5 objectives plus log-CAPEX spacing
/// so the selected front spans distinct investment tiers instead of clustering near-identical tiers.
/// Only marks the *best* extreme (`order[0]`) per minimization objective as infinite so the worst
/// extreme (e.g. `0%` PT Status Quo) never steals a mid-tier slot.
fn crowding_distances(pool: &[EvaluatedCandidate], front: &[usize]) -> Vec<f64> {
    let m = front.len();
    let mut dist = vec![0.0f64; m];
    if m <= 2 {
        dist.fill(f64::INFINITY);
        return dist;
    }
    let objs: Vec<[f64; 6]> = front
        .iter()
        .map(|&i| {
            let o = pool[i].pareto_objectives();
            let log_cap = (1.0 + pool[i].economics.capex_total_m.max(0.0) / 50.0).ln();
            [o[0], o[1], o[2], o[3], o[4], log_cap]
        })
        .collect();
    let weights = [1.0, 1.0, 1.0, 1.0, 1.0, 1.8];
    let mut order: Vec<usize> = (0..m).collect();
    for k in 0..6 {
        order.sort_by(|&a, &b| objs[a][k].total_cmp(&objs[b][k]));
        if k < 5 {
            dist[order[0]] = f64::INFINITY;
        }
        let span = objs[order[m - 1]][k] - objs[order[0]][k];
        if span <= 1e-9 {
            continue;
        }
        for pos in 1..(m - 1) {
            if dist[order[pos]].is_finite() {
                dist[order[pos]] +=
                    weights[k] * (objs[order[pos + 1]][k] - objs[order[pos - 1]][k]) / span;
            }
        }
    }
    dist
}

/// Selects up to `target_count` diverse, strictly feasible, within-budget, non-dominated
/// Pareto-optimal solutions. Returns empty `Vec` if NO strictly feasible within-budget candidate exists!
pub fn select_pareto_alternatives(
    all_candidates: Vec<EvaluatedCandidate>,
    target_count: usize,
) -> Vec<ParetoAlternative> {
    let k_target = target_count.clamp(1, 8);

    // Strictly retain engineering-feasible AND within-budget candidates only!
    let pool: Vec<EvaluatedCandidate> = all_candidates
        .into_iter()
        .filter(|c| c.is_feasible && c.within_budget)
        .collect();
    if pool.is_empty() {
        return Vec::new();
    }

    // 1. Run exact 5-objective non-dominated Pareto sorting FIRST (never discard a dominating candidate!)
    let mut non_dominated: Vec<usize> = Vec::new();
    for i in 0..pool.len() {
        let oi = pool[i].pareto_objectives();
        let is_dom =
            (0..pool.len()).any(|j| i != j && dominates(&pool[j].pareto_objectives(), &oi));
        if !is_dom {
            non_dominated.push(i);
        }
    }

    // 2. Deduplicate near-identical points AND prune epsilon-dominated / low-MBCR bloat!
    // Sort by increasing NPV cost first so we build a clean, monotonic incremental-BCR ladder.
    // Always protect the user's highest weighted-score candidate from economic thinning so explicit
    // user objective weights (e.g. npv_cost = 0) are always honored.
    non_dominated.sort_by(|&a, &b| {
        pool[a]
            .economics
            .npv_net_cost_m
            .total_cmp(&pool[b].economics.npv_net_cost_m)
            .then_with(|| pool[b].score.total_cmp(&pool[a].score))
    });
    let best_score_idx = non_dominated
        .iter()
        .copied()
        .max_by(|&a, &b| pool[a].score.total_cmp(&pool[b].score));
    let mut front_indices: Vec<usize> = Vec::new();
    for idx in non_dominated {
        let obj = pool[idx].pareto_objectives();
        let is_best_score = Some(idx) == best_score_idx;
        let mut redundant = front_indices.iter().any(|&kept| {
            let o = pool[kept].pareto_objectives();
            let cap_a = pool[kept].economics.capex_total_m;
            let cap_b = pool[idx].economics.capex_total_m;
            let cap_close = (cap_a - cap_b).abs() <= (cap_a.max(cap_b) * 0.14).max(14.0);
            let npv_close =
                (o[0] - obj[0]).abs() <= (o[0].abs().max(obj[0].abs()) * 0.08).max(10.0);
            let p90_close = (o[3] - obj[3]).abs() < 0.35;
            let co2_close = (o[4] - obj[4]).abs() < 400.0;
            let near_dup = (((o[0] - obj[0]).abs() < 1.5
                && (o[1] - obj[1]).abs() < 0.05
                && (o[2] - obj[2]).abs() < 0.25)
                || (cap_close
                    && npv_close
                    && (o[1] - obj[1]).abs() < 0.15
                    && (o[2] - obj[2]).abs() < 0.55))
                && p90_close
                && co2_close;
            if near_dup && !is_best_score {
                return true;
            }
            // Gate 1 (Epsilon-dominance): if `idx` costs >15% (and >$15M) more than `kept`, it must
            // deliver a material gain on at least one of PT share, clock time, P90, CO2, or welfare.
            let much_costlier = obj[0] > o[0] + (o[0].abs() * 0.15).max(15.0);
            if much_costlier && !is_best_score {
                let pt_gain = (-obj[2]) - (-o[2]);
                let time_gain = o[1] - obj[1];
                let p90_gain = o[3] - obj[3];
                let co2_gain_t = (-obj[4]) - (-o[4]);
                let welfare_gain = (pool[idx].fast_metrics.welfare_gain_min
                    - pool[kept].fast_metrics.welfare_gain_min)
                    as f64;
                if pt_gain < 0.4
                    && time_gain < 0.20
                    && p90_gain < 0.40
                    && co2_gain_t < 500.0
                    && welfare_gain < 0.25
                {
                    return true;
                }
            }
            false
        });
        // Gate 2 (Standard Incremental Benefit-Cost Ratio ladder): compare ONLY against the
        // immediately preceding kept investment tier (`front_indices.last()`), never against an
        // arbitrary earlier tiny anchor! Uses exact heterogeneous-VOT signed monetary Consumer
        // Surplus (`daily_welfare_gain_usd`) and the candidate's own horizon/discount rate.
        if !redundant && !is_best_score {
            if let Some(&prev) = front_indices.last() {
                let o = pool[prev].pareto_objectives();
                let delta_npv_m = obj[0] - o[0];
                if pool[idx].fast_metrics.total_trips >= 100_000.0
                    && delta_npv_m > 50.0
                    && obj[0] > o[0] + o[0].abs() * 0.20
                {
                    let delta_riders = (pool[idx].fast_metrics.served_transit_riders as f64
                        - pool[prev].fast_metrics.served_transit_riders as f64)
                        .max(0.0);
                    let marginal_npv_per_rider =
                        (delta_npv_m * 1_000_000.0) / delta_riders.max(1.0);
                    let e = &pool[idx].economics;
                    let years = if e.horizon_years > 0 {
                        e.horizon_years
                    } else {
                        25
                    };
                    let rate = if e.horizon_years > 0 {
                        e.discount_rate
                    } else {
                        0.04
                    };
                    let pv_factor = econ_model::pv_annuity_factor(years, rate);
                    let delta_daily_cs_usd = pool[idx].fast_metrics.daily_welfare_gain_usd
                        - pool[prev].fast_metrics.daily_welfare_gain_usd;
                    let co2_gain_t = (-obj[4]) - (-o[4]);
                    let cs_pv_m =
                        (delta_daily_cs_usd * econ_model::ANNUAL_EQUIVALENT_DAYS * pv_factor)
                            / 1_000_000.0;
                    let co2_pv_m = (co2_gain_t * 100.0 * pv_factor) / 1_000_000.0;
                    let mbcr = (cs_pv_m + co2_pv_m) / delta_npv_m;
                    if (marginal_npv_per_rider > 85_000.0 && mbcr < 0.28)
                        || (delta_npv_m > 500.0 && mbcr < 0.15)
                    {
                        redundant = true;
                    }
                }
            }
        }
        if !redundant {
            front_indices.push(idx);
        }
    }

    // 3. If the non-dominated front exceeds `k_target`, thin using anchors + NSGA-II crowding distance
    let chosen_indices: Vec<usize> = if front_indices.len() <= k_target {
        front_indices
    } else {
        let cd = crowding_distances(&pool, &front_indices);
        let mut picked: Vec<usize> = Vec::with_capacity(k_target);

        // Anchor 1: Highest weighted score (Recommended)
        if let Some(&best_idx) = front_indices
            .iter()
            .max_by(|&&a, &&b| pool[a].score.total_cmp(&pool[b].score))
        {
            picked.push(best_idx);
        }
        // Anchor 2: Lowest Net NPV cost (if room)
        if picked.len() < k_target {
            if let Some(&min_npv_idx) = front_indices.iter().min_by(|&&a, &&b| {
                pool[a]
                    .economics
                    .npv_net_cost_m
                    .total_cmp(&pool[b].economics.npv_net_cost_m)
            }) {
                if !picked.contains(&min_npv_idx) {
                    picked.push(min_npv_idx);
                }
            }
        }
        // Anchor 3: Highest Transit Share (if room)
        if picked.len() < k_target {
            if let Some(&max_pt_idx) = front_indices.iter().max_by(|&&a, &&b| {
                pool[a]
                    .fast_metrics
                    .transit_share_pct
                    .total_cmp(&pool[b].fast_metrics.transit_share_pct)
            }) {
                if !picked.contains(&max_pt_idx) {
                    picked.push(max_pt_idx);
                }
            }
        }
        // Remaining slots: greedy Farthest-Point Sampling in normalized `(log_capex, PT%, avg_time, NPV)`
        // space so intermediate investment tiers (e.g. Mid-Tier Tram/BRT/1-Metro) fill gaps cleanly
        // between Low-Cost Bus and Max-Ridership Metro!
        let log_cap = |idx: usize| (1.0 + pool[idx].economics.capex_total_m.max(0.0) / 50.0).ln();
        let norm_bounds = |f: &dyn Fn(usize) -> f64| -> (f64, f64) {
            let lo = front_indices
                .iter()
                .map(|&i| f(i))
                .fold(f64::INFINITY, f64::min);
            let hi = front_indices
                .iter()
                .map(|&i| f(i))
                .fold(f64::NEG_INFINITY, f64::max);
            (lo, (hi - lo).max(1e-6))
        };
        let (lc_lo, lc_sp) = norm_bounds(&log_cap);
        let (pt_lo, pt_sp) = norm_bounds(&|i| pool[i].fast_metrics.transit_share_pct as f64);
        let (tm_lo, tm_sp) = norm_bounds(&|i| pool[i].fast_metrics.avg_travel_time_min as f64);
        let (nv_lo, nv_sp) = norm_bounds(&|i| pool[i].economics.npv_net_cost_m);
        let feat = |i: usize| -> [f64; 4] {
            [
                1.6 * (log_cap(i) - lc_lo) / lc_sp,
                1.2 * (pool[i].fast_metrics.transit_share_pct as f64 - pt_lo) / pt_sp,
                0.7 * (pool[i].fast_metrics.avg_travel_time_min as f64 - tm_lo) / tm_sp,
                0.6 * (pool[i].economics.npv_net_cost_m - nv_lo) / nv_sp,
            ]
        };
        let has_profitable_transit = picked
            .iter()
            .any(|&i| !pool[i].network.lines.is_empty() && pool[i].economics.npv_net_cost_m <= 0.0);

        while picked.len() < k_target {
            let best_next = front_indices
                .iter()
                .enumerate()
                .filter(|(_, &idx)| !picked.contains(&idx))
                // Do not waste a mid-tier slot on 0-line Status Quo when a net-profitable transit option exists
                .filter(|(_, &idx)| !(has_profitable_transit && pool[idx].network.lines.is_empty()))
                .max_by(|&(pos_a, &a), &(pos_b, &b)| {
                    let min_dist = |cand: usize| -> f64 {
                        let fa = feat(cand);
                        picked
                            .iter()
                            .map(|&p| {
                                let fp = feat(p);
                                (0..4).map(|k| (fa[k] - fp[k]).powi(2)).sum::<f64>().sqrt()
                            })
                            .fold(f64::INFINITY, f64::min)
                    };
                    min_dist(a)
                        .total_cmp(&min_dist(b))
                        .then_with(|| cd[pos_a].total_cmp(&cd[pos_b]))
                        .then_with(|| pool[a].score.total_cmp(&pool[b].score))
                })
                .map(|(_, &idx)| idx);
            if let Some(idx) = best_next {
                picked.push(idx);
            } else {
                // Fallback if only baseline remains
                if let Some(&idx) = front_indices.iter().find(|&&i| !picked.contains(&i)) {
                    picked.push(idx);
                } else {
                    break;
                }
            }
        }
        picked
    };

    // Sort final non-dominated alternatives by increasing Net NPV Cost for a crisp Budget -> Premium ladder
    let mut final_indices = chosen_indices;
    final_indices.sort_by(|&a, &b| {
        pool[a]
            .economics
            .npv_net_cost_m
            .total_cmp(&pool[b].economics.npv_net_cost_m)
    });

    let best_transit_idx = final_indices
        .iter()
        .copied()
        .filter(|&i| !pool[i].network.lines.is_empty())
        .max_by(|&a, &b| pool[a].score.total_cmp(&pool[b].score));
    let max_ridership_idx = final_indices
        .iter()
        .copied()
        .filter(|&i| !pool[i].network.lines.is_empty())
        .max_by(|&a, &b| {
            pool[a]
                .fast_metrics
                .transit_share_pct
                .total_cmp(&pool[b].fast_metrics.transit_share_pct)
        });
    let min_transit_cost_idx = final_indices
        .iter()
        .copied()
        .find(|&i| !pool[i].network.lines.is_empty());

    final_indices
        .into_iter()
        .enumerate()
        .map(|(rank, idx)| {
            let c = pool[idx].clone();
            let has_metro = c
                .network
                .lines
                .iter()
                .any(|l| l.mode == transit_model::TransitMode::Metro);
            let has_tram = c
                .network
                .lines
                .iter()
                .any(|l| l.mode == transit_model::TransitMode::Tram);
            let has_brt = c
                .network
                .lines
                .iter()
                .any(|l| l.mode == transit_model::TransitMode::Brt);

            let mode_tag = if has_metro {
                "Metro + Feeder"
            } else if has_tram && has_brt {
                "Tram + BRT"
            } else if has_tram {
                "Tram Network"
            } else if has_brt {
                "BRT + Bus"
            } else if !c.network.lines.is_empty() {
                "Bus Network"
            } else {
                "Baseline"
            };

            let tier = if c.network.lines.is_empty() {
                "Status Quo"
            } else if Some(idx) == best_transit_idx {
                "Search pick"
            } else if Some(idx) == max_ridership_idx {
                "Max Ridership"
            } else if Some(idx) == min_transit_cost_idx {
                "Low cost"
            } else {
                "Balanced"
            };

            let label = format!("{tier} · {mode_tag}");
            let summary = format!(
                "{} lines · {:.1}% PT · {:.1}m avg · ${:.0}M CAPEX · ${:.0}M NPV",
                c.network.lines.len(),
                c.fast_metrics.transit_share_pct,
                c.fast_metrics.avg_travel_time_min,
                c.economics.capex_total_m,
                c.economics.npv_net_cost_m,
            );

            ParetoAlternative {
                id: (rank as u32) + 1,
                label,
                summary,
                score: c.score,
                is_feasible: c.is_feasible,
                within_budget: c.within_budget,
                network: c.network,
                fast_metrics: c.fast_metrics,
                economics: c.economics,
                validation: c.validation,
            }
        })
        .collect()
}
