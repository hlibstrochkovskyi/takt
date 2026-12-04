use crate::config::{ObjectiveWeights, ParetoAlternative};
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
    /// 3-objective minimization vector for NSGA-II non-dominated Pareto sorting:
    ///   0: Net NPV Cost ($M) — lower is better
    ///   1: Average Travel Time (min) — lower is better
    ///   2: Negative Transit Share (-%) — lower is better (i.e. maximize transit share)
    #[inline]
    pub fn pareto_objectives(&self) -> [f64; 3] {
        [
            self.economics.npv_net_cost_m.max(0.0),
            self.fast_metrics.avg_travel_time_min as f64,
            -(self.fast_metrics.transit_share_pct as f64),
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

    // Normalize each objective into comparable ~[0..100] scale
    let time_gain = ((base_t - (metrics.avg_travel_time_min as f64)) / base_t) * 100.0;
    let p90_score = ((base_t * 1.8 - (metrics.p90_travel_time_min as f64)) / (base_t * 1.8)) * 100.0;
    let pt_share = metrics.transit_share_pct as f64;
    // Cost term: log-compressed NPV penalty so $50M bus vs $800M metro trade off smoothly
    let cost_pen = (econ.npv_net_cost_m.max(0.0) / 25.0).ln_1p() * 18.0;
    let co2_gain = (econ.annual_co2_saved_tons / 1000.0).clamp(-20.0, 60.0);

    let mut score = w.travel_time * time_gain
        + w.transit_share * pt_share
        + w.equity_p90 * p90_score
        + w.co2_reduction * co2_gain
        - w.npv_cost * cost_pen;

    // Soft operational penalty for severe crowding / denied boardings
    if metrics.peak_crowding_ratio > 1.05 {
        score -= ((metrics.peak_crowding_ratio - 1.05) as f64).min(2.0) * 12.0;
    }

    // Hard engineering & budget feasibility penalties so valid networks ALWAYS outrank invalid ones
    if validation.error_count > 0 {
        score -= 500.0 + (validation.error_count as f64) * 150.0;
    }
    if !econ.within_budget {
        let over_c = (econ.capex_utilization_pct - 100.0).max(0.0);
        let over_o = (econ.opex_utilization_pct - 100.0).max(0.0);
        score -= 400.0 + (over_c + over_o) * 2.5;
    }

    score
}

fn dominates(a: &[f64; 3], b: &[f64; 3]) -> bool {
    let mut strictly_better = false;
    for k in 0..3 {
        if a[k] > b[k] + 1e-6 {
            return false;
        }
        if a[k] < b[k] - 1e-6 {
            strictly_better = true;
        }
    }
    strictly_better
}

/// Selects `target_count` (3–5) diverse Pareto-optimal solutions from all evaluated candidates,
/// strictly preferring engineering-feasible + within-budget networks whenever any exist.
pub fn select_pareto_alternatives(
    all_candidates: Vec<EvaluatedCandidate>,
    target_count: usize,
) -> Vec<ParetoAlternative> {
    if all_candidates.is_empty() {
        return Vec::new();
    }
    let k_target = target_count.clamp(1, 8);

    // Filter to strictly valid (engineering feasible + within budget) if any exist
    let valid_pool: Vec<EvaluatedCandidate> = all_candidates
        .iter()
        .filter(|c| c.is_feasible && c.within_budget)
        .cloned()
        .collect();
    let pool = if !valid_pool.is_empty() {
        valid_pool
    } else {
        // Fallback: prefer at least engineering-feasible, else best available (e.g. locked lines exceed budget)
        let eng_ok: Vec<EvaluatedCandidate> = all_candidates
            .iter()
            .filter(|c| c.is_feasible)
            .cloned()
            .collect();
        if !eng_ok.is_empty() {
            eng_ok
        } else {
            all_candidates
        }
    };

    // Deduplicate near-identical objective signatures
    let mut deduped: Vec<EvaluatedCandidate> = Vec::new();
    for cand in pool {
        let obj = cand.pareto_objectives();
        let exists = deduped.iter().any(|d| {
            let o = d.pareto_objectives();
            (o[0] - obj[0]).abs() < 1.5
                && (o[1] - obj[1]).abs() < 0.05
                && (o[2] - obj[2]).abs() < 0.25
        });
        if !exists {
            deduped.push(cand);
        }
    }

    // Extract non-dominated Pareto front (Rank 0)
    let mut front_indices = Vec::new();
    for i in 0..deduped.len() {
        let oi = deduped[i].pareto_objectives();
        let is_dominated = (0..deduped.len()).any(|j| i != j && dominates(&deduped[j].pareto_objectives(), &oi));
        if !is_dominated {
            front_indices.push(i);
        }
    }

    // If front has fewer than k_target solutions, supplement with highest-scoring distinct candidates
    let mut chosen_indices = front_indices;
    if chosen_indices.len() < k_target {
        let mut rest: Vec<usize> = (0..deduped.len())
            .filter(|i| !chosen_indices.contains(i))
            .collect();
        rest.sort_by(|&a, &b| deduped[b].score.total_cmp(&deduped[a].score));
        for idx in rest {
            if chosen_indices.len() >= k_target {
                break;
            }
            chosen_indices.push(idx);
        }
    }

    // If front has MORE than k_target solutions, pick diverse span across NPV cost + best weighted score!
    if chosen_indices.len() > k_target {
        chosen_indices.sort_by(|&a, &b| {
            deduped[a]
                .economics
                .npv_net_cost_m
                .total_cmp(&deduped[b].economics.npv_net_cost_m)
        });
        let mut picked = Vec::with_capacity(k_target);
        // Always include lowest-cost, highest-score, and highest-transit-share anchors
        picked.push(chosen_indices[0]);
        if let Some(&best_score_idx) = chosen_indices
            .iter()
            .max_by(|&&a, &&b| deduped[a].score.total_cmp(&deduped[b].score))
        {
            if !picked.contains(&best_score_idx) {
                picked.push(best_score_idx);
            }
        }
        let last_idx = *chosen_indices.last().unwrap();
        if !picked.contains(&last_idx) && picked.len() < k_target {
            picked.push(last_idx);
        }
        // Fill remaining slots evenly along the sorted NPV frontier
        let m = chosen_indices.len();
        for step in 1..m {
            if picked.len() >= k_target {
                break;
            }
            let pos = (step * (m - 1)) / k_target;
            let idx = chosen_indices[pos.min(m - 1)];
            if !picked.contains(&idx) {
                picked.push(idx);
            }
        }
        for idx in chosen_indices {
            if picked.len() >= k_target {
                break;
            }
            if !picked.contains(&idx) {
                picked.push(idx);
            }
        }
        chosen_indices = picked;
    }

    // Sort final alternatives by increasing Net NPV Cost so the UI presents a clean Budget -> Premium ladder
    chosen_indices.sort_by(|&a, &b| {
        deduped[a]
            .economics
            .npv_net_cost_m
            .total_cmp(&deduped[b].economics.npv_net_cost_m)
    });

    let best_score_overall = chosen_indices
        .iter()
        .map(|&i| deduped[i].score)
        .fold(f64::NEG_INFINITY, f64::max);

    let total_out = chosen_indices.len();
    chosen_indices
        .into_iter()
        .enumerate()
        .map(|(rank, idx)| {
            let c = deduped[idx].clone();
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
            } else {
                "Bus Network"
            };

            let tier = if (c.score - best_score_overall).abs() < 1e-6 {
                "Recommended"
            } else if rank == 0 {
                "Low-Cost ROI"
            } else if rank + 1 == total_out {
                "Max Ridership"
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
