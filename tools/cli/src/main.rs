//! Command line interface to the import, the simulation and the optimizer.

mod args;
mod bench;
mod calibrate;
mod ingest;
mod inspect;
mod optimize;
mod rl_server;
mod simulate;

use city_store::CityStore;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    name = "urban-cli",
    about = "Takt: traffic simulation and transit planning for real cities"
)]
struct Cli {
    /// Directory of the imported cities, by default the one of the desktop app.
    #[arg(long, global = true)]
    store_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Import a city from OpenStreetMap over the network.
    IngestBbox(ingest::BboxArgs),
    /// Import a city from a local .osm.pbf file.
    IngestPbf(ingest::PbfArgs),
    /// List the imported cities.
    List,
    /// Show the contents of a city.
    Inspect(inspect::InspectArgs),
    /// Simulate a day without transit, on request with several random seeds.
    Simulate(simulate::SimulateArgs),
    /// Propose transit networks.
    Optimize(optimize::OptimizeArgs),
    /// Compare simulated traffic with counts and optionally fit parameters to them.
    Calibrate(calibrate::CalibrateArgs),
    /// Time every part of the program on one city.
    BenchAll(bench::BenchArgs),
    /// Environment for reinforcement learning that speaks JSON lines on stdin and stdout.
    RlServer(rl_server::ServerArgs),
}

fn main() -> Result {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let store = match cli.store_dir {
        Some(dir) => CityStore::open(dir)?,
        None => CityStore::open_default()?,
    };
    match cli.command {
        Command::IngestBbox(args) => ingest::from_bbox(&store, args),
        Command::IngestPbf(args) => ingest::from_pbf(&store, args),
        Command::List => inspect::list(&store),
        Command::Inspect(args) => inspect::inspect(&store, args),
        Command::Simulate(args) => simulate::run(&store, args),
        Command::Optimize(args) => optimize::run(&store, args),
        Command::Calibrate(args) => calibrate::run(&store, args),
        Command::BenchAll(args) => bench::run(&store, args),
        Command::RlServer(args) => rl_server::run(&store, args),
    }
}
