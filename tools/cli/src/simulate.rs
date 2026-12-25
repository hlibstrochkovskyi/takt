use crate::args::{CityArgs, DemandArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use sim_engine::{run_meso_simulation, SimConfig, SimMetrics, SimProgress};
use std::sync::Arc;

#[derive(Args)]
pub struct SimulateArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    /// Let queues grow without blocking the street behind them.
    #[arg(long)]
    point_queues: bool,
    /// Days that travellers have to adapt to the traffic.
    #[arg(long, default_value_t = 6)]
    iters: u32,
    /// Simulate this many populations with different random seeds and report the spread.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=100))]
    seeds: u64,
}

pub fn run(store: &CityStore, args: SimulateArgs) -> Result {
    let world = args.city.load_real(store)?;
    let mut runs = Vec::new();
    for seed in args.demand.seed..args.demand.seed + args.seeds {
        let demand = args.demand.generate_with_seed(&world, seed)?;
        let config = SimConfig {
            equilibrium_iters: args.iters,
            point_queues: args.point_queues,
            max_visual_trips: 0,
            seed,
            ..Default::default()
        };
        let show = |p: SimProgress| eprintln!("[{:>3.0}%] {}", p.fraction * 100.0, p.message);
        let output = run_meso_simulation(&world, &demand, &config, None, Some(Arc::new(show)))?;
        if args.seeds == 1 {
            for t in demand.timings.iter().chain(&output.timings) {
                eprintln!("  {:<20} {:>8.1} ms", t.stage, t.duration_ms);
            }
        }
        runs.push(output.metrics);
    }
    print_measures(&runs);
    Ok(())
}

/// Mean of each measure, with its 95 % confidence interval if there are several runs.
fn print_measures(runs: &[SimMetrics]) {
    type Measure = (&'static str, fn(&SimMetrics) -> f64);
    const MEASURES: [Measure; 14] = [
        ("Trips", |m| m.total_trips as f64),
        ("Under way at midnight", |m| m.active_at_midnight as f64),
        ("Not started by midnight", |m| m.deferred_trips as f64),
        ("Without any route", |m| m.unreachable_trips as f64),
        ("By car, %", |m| m.car_share_pct as f64),
        ("By bicycle, %", |m| m.bike_share_pct as f64),
        ("On foot, %", |m| m.walk_share_pct as f64),
        ("Mean travel time, min", |m| m.avg_travel_time_min as f64),
        ("90th percentile, min", |m| m.p90_travel_time_min as f64),
        ("Mean car speed, km/h", |m| m.avg_car_speed_kmh as f64),
        ("Delay by traffic, %", |m| 100.0 * m.congestion_index as f64),
        ("Car traffic, 1000 km", |m| m.total_vkt_km / 1000.0),
        ("Forced queue exchanges", |m| m.gridlock_releases as f64),
        ("Distance from equilibrium, %", |m| {
            100.0 * m.relative_gap as f64
        }),
    ];
    for (name, value) in MEASURES {
        let values: Vec<f64> = runs.iter().map(value).collect();
        let (mean, margin) = confidence_interval(&values);
        match margin {
            Some(margin) => println!("{name:<30} {mean:>12.2} ± {margin:.2}"),
            None => println!("{name:<30} {mean:>12.2}"),
        }
    }
}

/// Mean and half the width of its 95 % confidence interval, `None` for a single value.
fn confidence_interval(values: &[f64]) -> (f64, Option<f64>) {
    /// Quantiles of Student's distribution for 1, 2, 3 … degrees of freedom.
    const STUDENT: [f64; 10] = [12.71, 4.30, 3.18, 2.78, 2.57, 2.45, 2.36, 2.31, 2.26, 2.23];
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let margin = (values.len() > 1).then(|| {
        let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
        let quantile = STUDENT.get(values.len() - 2).copied().unwrap_or(2.0);
        quantile * (variance / n).sqrt()
    });
    (mean, margin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_narrows_with_more_runs() {
        assert_eq!(confidence_interval(&[3.0]), (3.0, None));
        let (mean, few) = confidence_interval(&[1.0, 2.0, 3.0]);
        assert_eq!(mean, 2.0);
        // 4.30 · 1 / √3
        assert!((few.unwrap() - 2.483).abs() < 1e-3);
        let (_, many) = confidence_interval(&[1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0]);
        assert!(many < few);
    }
}
