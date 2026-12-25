use crate::Result;
use city_ingest::{
    ingest_from_overpass, ingest_from_pbf, CancelFlag, IngestOptions, IngestOutput, IngestProgress,
};
use city_store::CityStore;
use clap::Args;
use core_types::BBox;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Args)]
struct AreaArgs {
    #[arg(long)]
    name: String,
    #[arg(long, allow_hyphen_values = true)]
    min_lon: f64,
    #[arg(long, allow_hyphen_values = true)]
    min_lat: f64,
    #[arg(long, allow_hyphen_values = true)]
    max_lon: f64,
    #[arg(long, allow_hyphen_values = true)]
    max_lat: f64,
    /// Treat the ground as flat.
    #[arg(long)]
    no_dem: bool,
}

impl AreaArgs {
    fn options(self) -> Result<IngestOptions> {
        let bbox = BBox::new(self.min_lon, self.min_lat, self.max_lon, self.max_lat)?;
        let mut options = IngestOptions::new(self.name, bbox);
        options.fetch_dem = !self.no_dem;
        Ok(options)
    }
}

#[derive(Args)]
pub struct BboxArgs {
    #[command(flatten)]
    area: AreaArgs,
    /// Skip the buildings. Demand then follows the streets.
    #[arg(long)]
    no_buildings: bool,
}

#[derive(Args)]
pub struct PbfArgs {
    #[command(flatten)]
    area: AreaArgs,
    #[arg(long)]
    pbf: PathBuf,
}

fn show(progress: IngestProgress) {
    println!(
        "[{:>3.0}%] {:?}: {}",
        progress.fraction * 100.0,
        progress.stage,
        progress.message
    );
}

pub fn from_bbox(store: &CityStore, args: BboxArgs) -> Result {
    let mut options = args.area.options()?;
    options.include_buildings = !args.no_buildings;
    let outcome = ingest_from_overpass(store, &options, &CancelFlag::new(), Some(Arc::new(show)))?;
    print_summary(&outcome);
    Ok(())
}

pub fn from_pbf(store: &CityStore, args: PbfArgs) -> Result {
    let options = args.area.options()?;
    let progress = Some(Arc::new(show) as _);
    let outcome = ingest_from_pbf(store, &args.pbf, &options, &CancelFlag::new(), progress)?;
    print_summary(&outcome);
    Ok(())
}

fn print_summary(outcome: &IngestOutput) {
    let s = &outcome.summary;
    println!("\n{} ({})", s.name, s.id);
    println!(
        "{:.2} km², {} nodes, {} edges, {} buildings, {} water bodies, {} gateways",
        s.area_km2, s.num_nodes, s.num_edges, s.num_buildings, s.num_water_bodies, s.num_gateways
    );
    println!("Elevation {:.1} to {:.1} m", s.min_elev_m, s.max_elev_m);
    println!(
        "{:.2} MB in {}",
        s.file_size_bytes as f64 / 1048576.0,
        s.bundle_path
    );
    for t in &outcome.timings {
        println!("  {:<20} {:>8.1} ms", t.stage, t.duration_ms);
    }
}
