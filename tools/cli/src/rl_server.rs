use crate::args::{CityArgs, DemandArgs, DesignArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use core_types::synthetic::build_grid_city;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sim_engine::SimConfig;
use std::io::{BufRead, Write};
use transit_model::TransitNetwork;
use transit_opt::{OptimizerConfig, RlStepResponse, TransitDesignEnv, RL_ACTION_DIM};

#[derive(Args)]
pub struct ServerArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    #[command(flatten)]
    design: DesignArgs,
    #[arg(long, default_value_t = 16)]
    max_steps: u32,
    #[arg(long, default_value_t = 1.0)]
    gamma: f64,
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Reset,
    Step { action: usize },
    Close,
}

pub fn run(store: &CityStore, args: ServerArgs) -> Result {
    let world = args.city.load(store, || build_grid_city(8, 500.0))?;
    let demand = args.demand.generate(&world)?;
    let config = OptimizerConfig {
        econ: args.design.econ()?,
        allowed_modes: args.design.allowed_modes,
        max_new_lines: args.design.max_new_lines,
        seed: args.demand.seed,
        ..Default::default()
    };
    let (network, sim) = (TransitNetwork::default(), SimConfig::default());
    let mut env = TransitDesignEnv::new(
        world,
        &demand,
        &network,
        &sim,
        None,
        &config,
        args.max_steps,
    )?;
    env.set_gamma(args.gamma);

    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(Request::Reset) => reply(&mut stdout, &env.reset())?,
            Ok(Request::Step { action }) if action < RL_ACTION_DIM => {
                reply(&mut stdout, &summary(env.step(action)))?;
            }
            Ok(Request::Step { action }) => {
                let error = format!("action {action} is not below {RL_ACTION_DIM}");
                reply(&mut stdout, &json!({ "error": error }))?;
            }
            Ok(Request::Close) => break,
            Err(error) => reply(&mut stdout, &json!({ "error": error.to_string() }))?,
        }
    }
    Ok(())
}

fn reply(out: &mut impl Write, message: &impl Serialize) -> Result {
    serde_json::to_writer(&mut *out, message)?;
    writeln!(out)?;
    Ok(out.flush()?)
}

/// The parts of a step that a training needs, without the full economics and validation.
fn summary(step: RlStepResponse) -> serde_json::Value {
    json!({
        "obs": step.obs,
        "action_mask": step.action_mask,
        "reward": step.reward,
        "terminated": step.terminated,
        "truncated": step.truncated,
        "score": step.score,
        "is_feasible": step.is_feasible,
        "within_budget": step.within_budget,
        "step_index": step.step_index,
        "transit_share_pct": step.metrics.transit_share_pct,
        "avg_travel_time_min": step.metrics.avg_travel_time_min,
        "capex_total_m": step.economics.capex_total_m,
        "npv_net_cost_m": step.economics.npv_net_cost_m,
    })
}
