use crate::args::{CityArgs, DemandArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use core_types::synthetic::build_demo_sandbox_city;
use core_types::MetersXY;
use sim_engine::{
    compute_isochrone, encode_edge_loads_binary, encode_trajectories_binary,
    run_meso_simulation_with_transit_and_cache, IsochroneMode, SimConfig, SimOutput,
    SimRouterCache,
};
use std::time::Instant;
use transit_model::TransitNetwork;
use transit_opt::{optimize_transit_network, OptimizerConfig, Problem};

#[derive(Args)]
pub struct BenchArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    /// Let queues grow without blocking the street behind them.
    #[arg(long)]
    point_queues: bool,
    #[arg(long, default_value_t = 6)]
    iters: u32,
}

/// Runs a step, prints how long it took and what `about` says about the result.
fn timed<T>(
    name: &str,
    run: impl FnOnce() -> Result<T>,
    about: impl Fn(&T) -> String,
) -> Result<T> {
    let started = Instant::now();
    let result = run()?;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    println!("{name:<28} {ms:>9.1} ms  {}", about(&result));
    Ok(result)
}

fn describe(output: &SimOutput) -> String {
    let m = &output.metrics;
    format!(
        "car {:.1} %, transit {:.1} %, {:.1} min, {:.1} km/h, {:.1} % from equilibrium",
        m.car_share_pct,
        m.transit_share_pct,
        m.avg_travel_time_min,
        m.avg_car_speed_kmh,
        100.0 * m.relative_gap
    )
}

pub fn run(store: &CityStore, args: BenchArgs) -> Result {
    let world = timed(
        "Load the city",
        || args.city.load(store, build_demo_sandbox_city),
        |w| format!("{}, {} edges", w.meta.name, w.graph.num_edges()),
    )?;
    let demand = timed(
        "Generate the demand",
        || args.demand.generate(&world),
        |d| format!("{} trips", d.trips.len()),
    )?;
    let config = SimConfig {
        equilibrium_iters: args.iters,
        point_queues: args.point_queues,
        seed: args.demand.seed,
        ..Default::default()
    };
    let cache = timed(
        "Prepare the routing",
        || Ok(SimRouterCache::build_for_config(&world, &config)),
        |_| String::new(),
    )?;
    let simulate = |network: Option<&TransitNetwork>| {
        let cache = Some(&cache);
        let output = run_meso_simulation_with_transit_and_cache(
            &world, &demand, network, &config, cache, None, None,
        );
        output.map_err(Into::into)
    };
    let without = timed("Simulate without transit", || simulate(None), describe)?;

    let empty = TransitNetwork::default();
    let problem = Problem {
        world: &world,
        demand: &demand,
        network: &empty,
        sim_config: &config,
        road_times: Some(&without.period_road_tt),
    };
    let search = OptimizerConfig {
        seed: args.demand.seed,
        ..Default::default()
    };
    let result = timed(
        "Propose networks",
        || {
            Ok(optimize_transit_network(
                &problem, &search, None, None, None,
            )?)
        },
        |r| {
            format!(
                "{} tested, {} proposed",
                r.evaluated_candidates,
                r.alternatives.len()
            )
        },
    )?;
    let largest = result
        .alternatives
        .iter()
        .max_by_key(|a| a.network.lines.len());
    let network = largest.map_or(empty.clone(), |a| a.network.clone());
    let with = timed(
        "Simulate with transit",
        || simulate(Some(&network)),
        describe,
    )?;

    for mode in [IsochroneMode::Car, IsochroneMode::Transit] {
        let center = MetersXY::new(0.0, 0.0);
        let times = Some(&with.period_road_tt[..]);
        timed(
            &format!("Isochrone, {mode:?}"),
            || {
                Ok(compute_isochrone(
                    &world,
                    Some(&network),
                    times,
                    center,
                    8 * 3600,
                    mode,
                ))
            },
            |i| {
                format!(
                    "{:.0} % of the buildings within 30 min",
                    i.pct_buildings_30m
                )
            },
        )?;
    }
    timed(
        "Encode the results",
        || {
            let loads = encode_edge_loads_binary(&world, &with);
            Ok(loads.len() + encode_trajectories_binary(&world, &with).len())
        },
        |bytes| format!("{:.1} MB", *bytes as f64 / 1e6),
    )?;
    Ok(())
}
