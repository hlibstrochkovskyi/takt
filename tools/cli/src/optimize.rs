use crate::args::{CityArgs, DemandArgs, DesignArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use core_types::synthetic::build_grid_city;
use core_types::CityWorld;
use sim_engine::{run_meso_simulation, SimConfig};
use std::path::PathBuf;
use transit_model::TransitNetwork;
use transit_opt::{
    optimize_transit_network, simulate_alternatives, MlpPolicy, OptimizerConfig, ParetoAlternative,
    Problem,
};

#[derive(Args)]
pub struct OptimizeArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    #[command(flatten)]
    design: DesignArgs,
    /// Iterations of the search.
    #[arg(long, default_value_t = OptimizerConfig::default().max_iterations)]
    iters: u32,
    /// Simulate a full day with every proposal, with this many days to adapt. 0 skips it.
    #[arg(long, default_value_t = 0)]
    verify_iters: u32,
    /// Let queues grow without blocking the street behind them.
    #[arg(long)]
    point_queues: bool,
    /// Trained policy (.onnx or .json) that proposes networks to the search.
    #[arg(long)]
    policy: Option<PathBuf>,
}

pub fn run(store: &CityStore, args: OptimizeArgs) -> Result {
    let world = args.city.load(store, || build_grid_city(8, 500.0))?;
    let demand = args.demand.generate(&world)?;
    let policy = args
        .policy
        .as_deref()
        .map(MlpPolicy::load_from_path)
        .transpose()?;
    if let Some(policy) = &policy {
        let about = policy.summary();
        println!("Policy {} with layers {:?}", about.name, about.layer_dims);
    }
    let config = OptimizerConfig {
        econ: args.design.econ()?,
        allowed_modes: args.design.allowed_modes,
        max_new_lines: args.design.max_new_lines,
        max_iterations: args.iters,
        seed: args.demand.seed,
        ..Default::default()
    };
    let sim_config = SimConfig {
        equilibrium_iters: args.verify_iters.max(1),
        point_queues: args.point_queues,
        max_visual_trips: 0,
        seed: args.demand.seed,
        ..Default::default()
    };
    // The search reacts to changes of the traffic, so it should start from the simulated one.
    let without_transit = match args.verify_iters {
        0 => None,
        _ => Some(run_meso_simulation(
            &world,
            &demand,
            &sim_config,
            None,
            None,
        )?),
    };
    let problem = Problem {
        world: &world,
        demand: &demand,
        network: &TransitNetwork::default(),
        sim_config: &sim_config,
        road_times: without_transit
            .as_ref()
            .map(|output| &output.period_road_tt[..]),
    };
    let mut result = optimize_transit_network(&problem, &config, policy.as_ref(), None, None)?;
    println!(
        "{} networks tested in {:.1} s, {} of the final ones can be built",
        result.evaluated_candidates,
        result.duration_ms / 1000.0,
        result.feasible_candidates
    );
    if without_transit.is_some() {
        let show = |done, all| eprintln!("Simulated {done} of {all}");
        let reference = without_transit.as_ref();
        simulate_alternatives(&problem, &config.econ, &mut result, reference, None, show)?;
    }
    for alternative in &result.alternatives {
        print_alternative(&world, alternative, result.baseline_avg_time_min);
    }
    Ok(())
}

fn print_alternative(world: &CityWorld, alternative: &ParetoAlternative, usual_min: f32) {
    let (metrics, economics) = (&alternative.fast_metrics, &alternative.economics);
    println!(
        "\n{}. {} (score {:+.2})",
        alternative.id, alternative.label, alternative.score
    );
    println!(
        "   Estimated: transit {:.1} %, {:+.2} min per trip, {:+.0} car km, peak load {:.0} %",
        metrics.transit_share_pct,
        metrics.avg_travel_time_min - usual_min,
        -metrics.car_vkt_saved_km,
        100.0 * metrics.peak_crowding_ratio
    );
    if let Some(simulated) = &alternative.simulated {
        println!(
            "   Simulated: transit {:.1} %, {:+.2} min per trip, {:+.0} car km, peak load {:.0} %, \
             {} left behind",
            simulated.transit_share_pct,
            simulated.avg_time_change_min,
            simulated.car_vkt_change_km,
            100.0 * simulated.peak_crowding_ratio,
            simulated.denied_boardings
        );
    }
    let economics = alternative
        .simulated
        .as_ref()
        .map_or(economics, |s| &s.economics);
    println!(
        "   Investment ${:.0}M, operation ${:.1}M a year, net present cost ${:.0}M, CO2 {:+.1} kt a year",
        economics.capex_total_m,
        economics.annual_opex_m,
        economics.npv_net_cost_m,
        -economics.annual_co2_saved_tons / 1000.0
    );
    let network = &alternative.network;
    for line in &network.lines {
        let ridership = metrics.line_ridership.iter().find(|r| r.line_id == line.id);
        println!(
            "   {:<6} {:>5.1} km every {:>4.1} min, {:>6} passengers a day",
            line.name,
            line.one_way_length_m(world, &network.stops) / 1000.0,
            line.service.peak_headway_s as f32 / 60.0,
            ridership.map_or(0, |r| r.daily_boardings)
        );
    }
}
