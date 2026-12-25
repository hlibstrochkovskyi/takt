//! Networks that deserve an evaluation with the large sample.

use crate::config::ObjectiveWeights;
use crate::design::Candidate;
use econ_model::{BudgetMode, EconConfig};

const LIMIT: usize = 24;

/// The best networks by every goal and by every single measure in turn. The network without new
/// lines always qualifies, and two that miss the budget by little, because the larger sample may
/// bring them back.
pub(crate) fn select_finalists(
    pool: &[Candidate],
    goals: &[ObjectiveWeights],
    econ: &EconConfig,
) -> Vec<usize> {
    let mut chosen: Vec<usize> = pool
        .iter()
        .position(|c| c.genome.is_empty())
        .into_iter()
        .collect();
    chosen.extend(near_budget(pool, econ).into_iter().take(2));

    let valid: Vec<usize> = (0..pool.len()).filter(|&i| pool[i].is_valid()).collect();
    let ranked = |value: &dyn Fn(&Candidate) -> f64| {
        let mut order = valid.clone();
        order.sort_by(|&a, &b| value(&pool[b]).total_cmp(&value(&pool[a])));
        order.into_iter()
    };
    let mut rankings: Vec<_> = goals
        .iter()
        .map(|goal| ranked(&|c| c.score(goal)))
        .collect();
    let measures = pool.first().map_or(0, |c| c.gains.as_array().len());
    rankings.extend((0..measures).map(|k| ranked(&|c| c.gains.as_array()[k])));
    while chosen.len() < LIMIT {
        let mut found = false;
        for ranking in &mut rankings {
            if let Some(next) = ranking.find(|i| !chosen.contains(i)) {
                chosen.push(next);
                found = true;
            }
        }
        if !found {
            break;
        }
    }
    chosen.truncate(LIMIT);
    chosen
}

/// Networks that only miss the limit on the annual cost, the closest first. Fares may cover the
/// rest, while the investment does not depend on the sample.
fn near_budget(pool: &[Candidate], econ: &EconConfig) -> Vec<usize> {
    let BudgetMode::RealisticBudget { max_capex_m, .. } = econ.budget_mode else {
        return Vec::new();
    };
    let misses_opex = |c: &Candidate| {
        c.validation.error_count == 0
            && !c.economics.within_budget
            && c.economics.capex_total_m <= max_capex_m
    };
    let mut near: Vec<usize> = (0..pool.len()).filter(|&i| misses_opex(&pool[i])).collect();
    let excess = |i: &usize| pool[*i].economics.opex_utilization_pct;
    near.sort_by(|a, b| excess(a).total_cmp(&excess(b)));
    near
}
