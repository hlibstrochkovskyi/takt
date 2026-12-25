use crate::args::{CityArgs, DemandArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use core_types::EdgeId;
use sim_engine::{
    calibrate_sim_parameters, parse_traffic_counts_csv, run_meso_simulation, CalibrationReport,
    SimConfig,
};
use std::path::PathBuf;
use transit_model::TransitNetwork;

#[derive(Args)]
pub struct CalibrateArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    /// CSV file with the columns `label,lon,lat,bearing,period,vph` or `label,edge,period,vph`.
    /// The bearing is the driving direction in degrees clockwise from north and may be left out.
    #[arg(long)]
    counts: PathBuf,
    /// Fit parameters of the mode choice to the counts instead of only reporting.
    #[arg(long)]
    tune: bool,
}

pub fn run(store: &CityStore, args: CalibrateArgs) -> Result {
    const ROUNDS: usize = 4;
    let world = args.city.load_real(store)?;
    let counts = parse_traffic_counts_csv(&std::fs::read_to_string(&args.counts)?)?;
    let demand = args.demand.generate(&world)?;
    let config = SimConfig {
        max_visual_trips: 0,
        seed: args.demand.seed,
        ..Default::default()
    };
    let simulated = run_meso_simulation(&world, &demand, &config, None, None)?;
    let result = calibrate_sim_parameters(
        &world,
        &demand,
        &TransitNetwork::default(),
        config,
        Some(&simulated.period_road_tt),
        &counts,
        if args.tune { ROUNDS } else { 0 },
    )?;
    if args.tune {
        println!("Before:");
        print_fit(&result.initial_report);
        let tuned = &result.calibrated_config;
        println!(
            "After {} evaluations with car_monetary_equiv_s = {:.1}, mnl_theta_per_min = {:.4}, \
             bike_discomfort_mult = {:.2}:",
            result.evaluations,
            tuned.car_monetary_equiv_s,
            tuned.mnl_theta_per_min,
            tuned.bike_discomfort_mult
        );
    }
    let report = &result.calibrated_report;
    print_fit(report);
    for item in &report.items {
        let error = item
            .error_pct()
            .map_or("-".to_string(), |pct| format!("{pct:+.1} %"));
        let street = world.geometry.edge_name(EdgeId::new(item.edge));
        println!(
            "  {:<24} {:>7.0} simulated, {:>7.0} counted, {error:>9}, GEH {:.1}, {} (edge {}, {:.0} m away)",
            item.label,
            item.modeled,
            item.observed,
            item.geh,
            street.unwrap_or("unnamed street"),
            item.edge,
            item.snap_dist_m
        );
    }
    Ok(())
}

fn print_fit(report: &CalibrationReport) {
    println!(
        "{} counts, {} without a street nearby. GEH: median {:.1}, mean {:.1}, max {:.1}, \
         below 5 for {:.0} %, below 10 for {:.0} %",
        report.items.len(),
        report.rejected,
        report.median_geh,
        report.mean_geh,
        report.max_geh,
        report.pct_geh_under_5,
        report.pct_geh_under_10
    );
    println!(
        "Root mean square error {:.0} vehicles/h, mean absolute error {:.0} %, R² {:.2}. {}",
        report.rmse,
        report.mean_abs_error_pct,
        report.r_squared,
        if report.passes() {
            "At least 85 % are below 5, the usual requirement."
        } else {
            "The usual requirement of 85 % below 5 is not met."
        }
    );
}
