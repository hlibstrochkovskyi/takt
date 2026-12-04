use city_ingest::{ingest_from_overpass, ingest_from_pbf, CancelFlag, IngestOptions};
use city_store::CityStore;
use clap::{Parser, Subcommand};
use core_types::BBox;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "urban-cli", about = "Headless CLI for urban city ingestion, inspection, and benchmarks")]
struct Cli {
    /// Custom data directory root (defaults to OS local data dir)
    #[arg(long)]
    store_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Fetch a city bounding box via Overpass API + AWS Terrarium DEM
    IngestBbox {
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
        #[arg(long, default_value_t = false)]
        no_dem: bool,
        #[arg(long, default_value_t = false)]
        no_buildings: bool,
    },
    /// Stream-parse a local .osm.pbf extract clipped to a bounding box
    IngestPbf {
        #[arg(long)]
        name: String,
        #[arg(long)]
        pbf: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        min_lon: f64,
        #[arg(long, allow_hyphen_values = true)]
        min_lat: f64,
        #[arg(long, allow_hyphen_values = true)]
        max_lon: f64,
        #[arg(long, allow_hyphen_values = true)]
        max_lat: f64,
        #[arg(long, default_value_t = false)]
        no_dem: bool,
    },
    /// List cached .city bundles in the local catalog
    List,
    /// Load and benchmark a cached .city bundle by UUID
    Inspect {
        #[arg(long)]
        id: Uuid,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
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
        Commands::IngestBbox {
            name,
            min_lon,
            min_lat,
            max_lon,
            max_lat,
            no_dem,
            no_buildings,
        } => {
            let bbox = BBox::new(min_lon, min_lat, max_lon, max_lat)?;
            let mut opts = IngestOptions::new(name, bbox);
            opts.fetch_dem = !no_dem;
            opts.include_buildings = !no_buildings;
            let cancel = CancelFlag::new();
            let progress = Arc::new(|p: city_ingest::IngestProgress| {
                println!("[{:>3.0}%] {:?}: {}", p.fraction * 100.0, p.stage, p.message);
            });
            let out = ingest_from_overpass(&store, &opts, &cancel, Some(progress))?;
            print_summary(&out.summary, &out.timings);
        }
        Commands::IngestPbf {
            name,
            pbf,
            min_lon,
            min_lat,
            max_lon,
            max_lat,
            no_dem,
        } => {
            let bbox = BBox::new(min_lon, min_lat, max_lon, max_lat)?;
            let mut opts = IngestOptions::new(name, bbox);
            opts.fetch_dem = !no_dem;
            let cancel = CancelFlag::new();
            let progress = Arc::new(|p: city_ingest::IngestProgress| {
                println!("[{:>3.0}%] {:?}: {}", p.fraction * 100.0, p.stage, p.message);
            });
            let out = ingest_from_pbf(&store, &pbf, &opts, &cancel, Some(progress))?;
            print_summary(&out.summary, &out.timings);
        }
        Commands::List => {
            let cities = store.list_cities()?;
            if cities.is_empty() {
                println!("No cached cities in {}", store.root().display());
            } else {
                for c in cities {
                    println!(
                        "{} | {:<24} | {:>6.2} km² | nodes={:<6} edges={:<6} bldgs={:<6} | {:.1}..{:.1}m | {:.2} MB",
                        c.id,
                        c.name,
                        c.area_km2,
                        c.num_nodes,
                        c.num_edges,
                        c.num_buildings,
                        c.min_elev_m,
                        c.max_elev_m,
                        (c.file_size_bytes as f64) / (1024.0 * 1024.0)
                    );
                }
            }
        }
        Commands::Inspect { id } => {
            let t0 = Instant::now();
            let world = store.load_city(id)?;
            let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let max_grade = world
                .graph
                .edge_max_grade_pct
                .iter()
                .copied()
                .fold(0.0f32, f32::max);
            let steep_edges = world
                .graph
                .edge_max_grade_pct
                .iter()
                .filter(|&&g| g > 6.0)
                .count();
            println!("City: {} ({})", world.meta.name, world.meta.id);
            println!("Load time: {:.2} ms", load_ms);
            println!("Area: {:.2} km²", world.meta.area_km2);
            println!(
                "Graph: {} nodes, {} directed edges ({} steep >6%, max grade {:.1}%)",
                world.graph.num_nodes(),
                world.graph.num_edges(),
                steep_edges,
                max_grade
            );
            println!(
                "DEM: {}x{} (cell {:.1}m), elev {:.1}m .. {:.1}m",
                world.dem.cols,
                world.dem.rows,
                world.dem.cell_size_m,
                world.dem.min_elev_m,
                world.dem.max_elev_m
            );
            println!(
                "Context: {} buildings, {} POIs, {} water bodies, {} gateways",
                world.buildings.len(),
                world.pois.len(),
                world.water_bodies.len(),
                world.gateways.len()
            );
        }
    }

    Ok(())
}

fn print_summary(
    s: &city_store::CachedCitySummary,
    timings: &[core_types::StageTiming],
) {
    println!("\n=== Ingested City ===");
    println!("ID:         {}", s.id);
    println!("Name:       {}", s.name);
    println!("Area:       {:.2} km²", s.area_km2);
    println!("Nodes:      {}", s.num_nodes);
    println!("Edges:      {}", s.num_edges);
    println!("Buildings:  {}", s.num_buildings);
    println!("Water:      {}", s.num_water_bodies);
    println!("Gateways:   {}", s.num_gateways);
    println!("Elevation:  {:.1}m .. {:.1}m", s.min_elev_m, s.max_elev_m);
    println!("Bundle:     {:.2} MB ({})", (s.file_size_bytes as f64) / (1024.0 * 1024.0), s.bundle_path);
    println!("Timings:");
    for t in timings {
        println!("  - {:<20} {:>8.1} ms", t.stage, t.duration_ms);
    }
}
