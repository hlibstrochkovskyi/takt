use city_ingest::{ingest_from_overpass, ingest_from_pbf, CancelFlag, IngestOptions};
use city_store::CityStore;
use clap::{Parser, Subcommand};
use core_types::BBox;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "takt-cli", about = "Takt — Headless CLI for urban mobility simulation, transit optimization, and benchmarks")]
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
    /// Run deterministic demand generation and 24-hour mesoscopic traffic simulation
    Simulate {
        #[arg(long)]
        id: Uuid,
        #[arg(long, default_value_t = 60_000)]
        population: u32,
        #[arg(long, default_value_t = 6)]
        iters: u32,
        #[arg(long, default_value_t = 42)]
        seed: u64,
    },
    /// Run multi-objective Lock & Optimize (optionally guided by a trained .onnx / .json RL policy)
    Optimize {
        /// Cached city UUID (omit to use canonical synthetic benchmark city)
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long, default_value_t = 20_000)]
        population: u32,
        #[arg(long, default_value_t = 24)]
        iters: u32,
        #[arg(long, default_value_t = 4)]
        max_new_lines: usize,
        #[arg(long)]
        max_capex_m: Option<f64>,
        #[arg(long)]
        max_opex_m: Option<f64>,
        /// Comma-separated allowed transit modes (bus,brt,tram,metro)
        #[arg(long)]
        allowed_modes: Option<String>,
        /// Optional path to a trained .onnx or .json RL policy for Hybrid RL + ALNS optimization
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long, default_value_t = 2026)]
        seed: u64,
    },
    /// Run persistent stdio JSON-lines Gymnasium RL MDP server wrapping TransitDesignEnv
    RlServer {
        /// Cached city UUID (omit to use canonical synthetic training city)
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long, default_value_t = 12_000)]
        population: u32,
        #[arg(long, default_value_t = 4)]
        max_new_lines: usize,
        #[arg(long, default_value_t = 8)]
        max_steps: u32,
        #[arg(long)]
        max_capex_m: Option<f64>,
        #[arg(long)]
        max_opex_m: Option<f64>,
        /// Comma-separated allowed transit modes (bus,brt,tram,metro)
        #[arg(long)]
        allowed_modes: Option<String>,
        #[arg(long, default_value_t = 1.0)]
        gamma: f64,
        #[arg(long, default_value_t = 42)]
        seed: u64,
    },
    /// Benchmark EVERY subsystem end-to-end (demand, baseline sim, multimodal transit sim, isochrones, optimizer, RL, binary export)
    BenchAll {
        /// Cached city UUID (omit to benchmark Instant Demo Sandbox City)
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long, default_value_t = 60_000)]
        population: u32,
        #[arg(long, default_value_t = 6)]
        iters: u32,
        #[arg(long, default_value_t = 42)]
        seed: u64,
    },
}

fn parse_budget_mode(
    max_capex_m: Option<f64>,
    max_opex_m: Option<f64>,
) -> Result<econ_model::BudgetMode, Box<dyn std::error::Error>> {
    if let Some(c) = max_capex_m {
        if !c.is_finite() || c < 0.0 {
            return Err(format!("--max-capex-m must be finite and >= 0, got {c}").into());
        }
    }
    if let Some(o) = max_opex_m {
        if !o.is_finite() || o < 0.0 {
            return Err(format!("--max-opex-m must be finite and >= 0, got {o}").into());
        }
    }
    Ok(match (max_capex_m, max_opex_m) {
        (Some(c), Some(o)) => econ_model::BudgetMode::RealisticBudget {
            max_capex_m: c,
            max_annual_opex_m: o,
        },
        (Some(c), None) => econ_model::BudgetMode::RealisticBudget {
            max_capex_m: c,
            max_annual_opex_m: f64::INFINITY,
        },
        (None, Some(o)) => econ_model::BudgetMode::RealisticBudget {
            max_capex_m: f64::INFINITY,
            max_annual_opex_m: o,
        },
        (None, None) => econ_model::BudgetMode::InfiniteSandbox,
    })
}

fn parse_allowed_modes(
    raw: Option<&str>,
) -> Result<Vec<transit_model::TransitMode>, Box<dyn std::error::Error>> {
    let Some(spec) = raw else {
        return Ok(vec![
            transit_model::TransitMode::Bus,
            transit_model::TransitMode::Brt,
            transit_model::TransitMode::Tram,
            transit_model::TransitMode::Metro,
        ]);
    };
    let mut modes = Vec::new();
    for part in spec.split(',') {
        let p = part.trim().to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        let m = match p.as_str() {
            "bus" => transit_model::TransitMode::Bus,
            "brt" => transit_model::TransitMode::Brt,
            "tram" => transit_model::TransitMode::Tram,
            "metro" => transit_model::TransitMode::Metro,
            other => {
                return Err(format!(
                    "unknown mode '{other}' in --allowed-modes (expected bus,brt,tram,metro)"
                )
                .into());
            }
        };
        if !modes.contains(&m) {
            modes.push(m);
        }
    }
    if modes.is_empty() {
        return Err("--allowed-modes must specify at least one mode".into());
    }
    Ok(modes)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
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
        Commands::Simulate {
            id,
            population,
            iters,
            seed,
        } => {
            let t_load = Instant::now();
            let world = store.load_city(id)?;
            println!(
                "Loaded '{}' in {:.1} ms ({} nodes, {} edges)",
                world.meta.name,
                t_load.elapsed().as_secs_f64() * 1000.0,
                world.graph.num_nodes(),
                world.graph.num_edges()
            );

            let d_cfg = demand_gen::DemandConfig {
                population,
                seed,
                ..Default::default()
            };
            let demand = demand_gen::generate_demand(&world, &d_cfg)?;
            println!(
                "Demand: {} trips (scale 1:{}), {} H3 zones, {} top desire lines",
                demand.trips.len(),
                demand.trips.agent_scale,
                demand.patterns.zones.len(),
                demand.patterns.top_desire_lines.len()
            );

            let s_cfg = sim_engine::SimConfig {
                equilibrium_iters: iters,
                seed,
                ..Default::default()
            };
            let progress = Arc::new(|p: sim_engine::SimProgress| {
                println!("[{:>3.0}%] {}", p.fraction * 100.0, p.message);
            });
            let out = sim_engine::run_meso_simulation(&world, &demand, &s_cfg, None, Some(progress))?;
            let m = &out.metrics;
            println!("\n=== 24h Equilibrium KPIs ===");
            println!("Total Trips:     {}", m.total_trips);
            println!(
                "Mode Share:      Car {:.1}% ({}) | Walk {:.1}% ({})",
                m.car_share_pct, m.car_trips, m.walk_share_pct, m.walk_trips
            );
            println!(
                "Travel Time:     Avg {:.1} min | P50 {:.1} min | P90 {:.1} min",
                m.avg_travel_time_min, m.p50_travel_time_min, m.p90_travel_time_min
            );
            println!(
                "Car Network:     Avg {:.1} km/h | Congestion +{:.1}% | VKT {:.0} km | Gridlock rel {}",
                m.avg_car_speed_kmh,
                m.congestion_index * 100.0,
                m.total_vkt_km,
                m.gridlock_releases
            );
            println!("Timings:");
            for t in demand.timings.iter().chain(out.timings.iter()) {
                println!("  - {:<20} {:>8.1} ms", t.stage, t.duration_ms);
            }
        }
        Commands::Optimize {
            id,
            population,
            iters,
            max_new_lines,
            max_capex_m,
            max_opex_m,
            allowed_modes,
            policy,
            seed,
        } => {
            let budget_mode = parse_budget_mode(max_capex_m, max_opex_m)?;
            let modes = parse_allowed_modes(allowed_modes.as_deref())?;

            let world = match id {
                Some(uid) => store.load_city(uid)?,
                None => core_types::synthetic::build_grid_city(8, 500.0),
            };
            let demand = demand_gen::generate_demand(
                &world,
                &demand_gen::DemandConfig {
                    population,
                    seed,
                    ..Default::default()
                },
            )?;
            let loaded_policy = match policy {
                Some(ref p) => {
                    let pol = transit_opt::MlpPolicy::load_from_path(p)?;
                    let sum = pol.summary();
                    println!(
                        "Loaded RL policy '{}' ({}, layers={:?}, params={})",
                        sum.name, sum.format, sum.layer_dims, sum.total_params
                    );
                    Some(pol)
                }
                None => None,
            };

            let opt_cfg = transit_opt::OptimizerConfig {
                econ: econ_model::EconConfig {
                    budget_mode,
                    ..Default::default()
                },
                allowed_modes: modes,
                max_new_lines,
                max_iterations: iters,
                seed,
                ..Default::default()
            };
            let base = transit_model::TransitNetwork::default();
            let res = transit_opt::optimize_transit_network_with_policy(
                &world,
                &demand,
                &base,
                sim_engine::SimConfig::default(),
                None,
                &opt_cfg,
                loaded_policy.as_ref(),
                None,
                None,
            )?;
            println!(
                "\n=== Pareto Optimization Complete ({} tested, {} feasible, {:.1} ms) ===",
                res.evaluated_candidates, res.feasible_candidates, res.duration_ms
            );
            for alt in &res.alternatives {
                println!(
                    "  #{:<2} {:<30} | {}",
                    alt.id, alt.label, alt.summary
                );
            }
        }
        Commands::BenchAll {
            id,
            population,
            iters,
            seed,
        } => {
            let t_load = Instant::now();
            let world = match id {
                Some(uid) => store.load_city(uid)?,
                None => core_types::synthetic::build_demo_sandbox_city(),
            };
            let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
            println!(
                "=== FULL-PIPELINE BENCHMARK: '{}' ({:.2} km², {} nodes, {} edges) ===",
                world.meta.name,
                world.meta.area_km2,
                world.graph.num_nodes(),
                world.graph.num_edges()
            );
            println!("1. Load City:                 {:>8.1} ms", load_ms);

            let t_dem = Instant::now();
            let demand = demand_gen::generate_demand(
                &world,
                &demand_gen::DemandConfig {
                    population,
                    seed,
                    ..Default::default()
                },
            )?;
            let dem_ms = t_dem.elapsed().as_secs_f64() * 1000.0;
            println!(
                "2. Demand Gen ({:>6} trips): {:>8.1} ms",
                demand.trips.len(),
                dem_ms
            );

            // 3. Baseline Car + Walk 24h Equilibrium Sim (cold build of `SimRouterCache`, reused for MultiModal!)
            let sim_cfg = sim_engine::SimConfig {
                equilibrium_iters: iters,
                seed,
                ..Default::default()
            };
            let t_base = Instant::now();
            let router_cache = sim_engine::SimRouterCache::build(
                &world,
                sim_cfg.walk_speed_mps,
                sim_cfg.max_walk_dist_m,
            );
            let base_sim = sim_engine::run_meso_simulation_with_transit_and_cache(
                &world,
                &demand,
                None,
                &sim_cfg,
                Some(&router_cache),
                None,
                None,
            )?;
            let base_ms = t_base.elapsed().as_secs_f64() * 1000.0;
            println!(
                "3. Baseline 24h Sim ({} it):  {:>8.1} ms | Car {:.1}% | Walk {:.1}% | Avg {:.1}m | {:.1} km/h | Gridlock {}",
                iters,
                base_ms,
                base_sim.metrics.car_share_pct,
                base_sim.metrics.walk_share_pct,
                base_sim.metrics.avg_travel_time_min,
                base_sim.metrics.avg_car_speed_kmh,
                base_sim.metrics.gridlock_releases
            );
            for st in &base_sim.timings {
                println!("     - {:<22} {:>8.1} ms", st.stage, st.duration_ms);
            }

            // 4. Pareto Optimizer + Multi-Modal Network Synthesis (ALNS + Hybrid RL Policy!)
            let opt_cfg = transit_opt::OptimizerConfig {
                econ: econ_model::EconConfig::default(),
                max_new_lines: 4,
                max_iterations: 24,
                pareto_count: 4,
                seed,
                ..Default::default()
            };
            let empty_net = transit_model::TransitNetwork::default();
            let t_opt = Instant::now();
            let opt_res = transit_opt::optimize_transit_network_with_policy(
                &world,
                &demand,
                &empty_net,
                sim_engine::SimConfig::default(),
                Some(&base_sim.period_road_tt),
                &opt_cfg,
                None,
                None,
                None,
            )?;
            let opt_ms = t_opt.elapsed().as_secs_f64() * 1000.0;
            println!(
                "4. Pareto Optimizer (ALNS):   {:>8.1} ms | {} tested, {} feasible, {} Pareto pts",
                opt_ms,
                opt_res.evaluated_candidates,
                opt_res.feasible_candidates,
                opt_res.alternatives.len()
            );
            for alt in &opt_res.alternatives {
                println!("     #{} {} | {}", alt.id, alt.label, alt.summary);
            }

            // Pick the richest multi-modal transit alternative (highest line count) for full 24h Transit+RAPTOR sim!
            let transit_net = opt_res
                .alternatives
                .iter()
                .max_by_key(|a| a.network.lines.len())
                .map(|a| a.network.clone())
                .unwrap_or_default();

            // 5. Multi-Modal 24h Sim WITH Transit + RAPTOR Crowding Feedback (warm `SimRouterCache`, as in Desktop!)
            let t_mm = Instant::now();
            let mm_sim = sim_engine::run_meso_simulation_with_transit_and_cache(
                &world,
                &demand,
                if transit_net.lines.is_empty() {
                    None
                } else {
                    Some(&transit_net)
                },
                &sim_cfg,
                Some(&router_cache),
                None,
                None,
            )?;
            let mm_ms = t_mm.elapsed().as_secs_f64() * 1000.0;
            println!(
                "5. MultiModal Sim ({} lines): {:>8.1} ms | Car {:.1}% | PT {:.1}% | Walk {:.1}% | Avg {:.1}m | {:.1} km/h | PeakLoad {:.2}",
                transit_net.lines.len(),
                mm_ms,
                mm_sim.metrics.car_share_pct,
                mm_sim.metrics.transit_share_pct,
                mm_sim.metrics.walk_share_pct,
                mm_sim.metrics.avg_travel_time_min,
                mm_sim.metrics.avg_car_speed_kmh,
                mm_sim.metrics.peak_crowding_ratio
            );
            for st in &mm_sim.timings {
                println!("     - {:<22} {:>8.1} ms", st.stage, st.duration_ms);
            }

            // 6. Isochrones (Car + Transit)
            let center = core_types::MetersXY::new(0.0, 0.0);
            let t_iso = Instant::now();
            let iso_car = sim_engine::compute_isochrone(
                &world,
                Some(&transit_net),
                Some(&mm_sim.period_road_tt),
                center,
                8 * 3600,
                sim_engine::IsochroneMode::Car,
            );
            let iso_pt = sim_engine::compute_isochrone(
                &world,
                Some(&transit_net),
                Some(&mm_sim.period_road_tt),
                center,
                8 * 3600,
                sim_engine::IsochroneMode::Transit,
            );
            let iso_ms = t_iso.elapsed().as_secs_f64() * 1000.0;
            println!(
                "6. Isochrones (Car + PT):     {:>8.1} ms | 30m reach: Car {:.0}%, PT {:.0}%",
                iso_ms,
                iso_car.pct_buildings_30m,
                iso_pt.pct_buildings_30m
            );

            // 7. Validation + Economics + Binary GPU Export (URTL + URTR)
            let t_val = Instant::now();
            let val = transit_model::validate_transit_network(&world, &transit_net);
            let econ = econ_model::evaluate_economics(
                &world,
                &transit_net,
                &econ_model::EconConfig::default(),
                mm_sim.metrics.transit_trips,
                (base_sim.metrics.total_vkt_km - mm_sim.metrics.total_vkt_km).max(0.0),
            );
            let val_ms = t_val.elapsed().as_secs_f64() * 1000.0;
            let t_bin = Instant::now();
            let urtl = sim_engine::encode_edge_loads_binary(&world, &mm_sim);
            let urtr = sim_engine::encode_trajectories_binary(&world, &mm_sim);
            let bin_ms = t_bin.elapsed().as_secs_f64() * 1000.0;
            println!(
                "7. Validate + Economics:      {:>8.1} ms | valid={} | CAPEX ${:.0}M | OPEX ${:.1}M/yr",
                val_ms, val.is_valid, econ.capex_total_m, econ.annual_opex_m
            );
            println!(
                "8. Binary GPU Export:         {:>8.1} ms | URTL {:.1} KB, URTR {:.1} KB",
                bin_ms,
                (urtl.len() as f64) / 1024.0,
                (urtr.len() as f64) / 1024.0
            );
        }
        Commands::RlServer {
            id,
            population,
            max_new_lines,
            max_steps,
            max_capex_m,
            max_opex_m,
            allowed_modes,
            gamma,
            seed,
        } => {
            use std::io::{BufRead, Write};

            #[derive(serde::Deserialize)]
            #[serde(tag = "cmd", rename_all = "snake_case")]
            enum RlCmd {
                Reset,
                Step { action: i64 },
                Close,
            }

            #[derive(serde::Serialize)]
            struct CompactStepReply {
                obs: Vec<f32>,
                action_mask: Vec<bool>,
                reward: f64,
                terminated: bool,
                truncated: bool,
                score: f64,
                is_feasible: bool,
                within_budget: bool,
                step_index: u32,
                transit_share_pct: f32,
                avg_travel_time_min: f32,
                capex_total_m: f64,
                npv_net_cost_m: f64,
            }

            #[derive(serde::Serialize)]
            struct ErrorReply {
                error: String,
            }

            let budget_mode = parse_budget_mode(max_capex_m, max_opex_m)?;
            let modes = parse_allowed_modes(allowed_modes.as_deref())?;

            let world = match id {
                Some(uid) => store.load_city(uid)?,
                None => core_types::synthetic::build_grid_city(8, 500.0),
            };
            let demand = demand_gen::generate_demand(
                &world,
                &demand_gen::DemandConfig {
                    population,
                    seed,
                    ..Default::default()
                },
            )?;
            let base = transit_model::TransitNetwork::default();
            let opt_cfg = transit_opt::OptimizerConfig {
                econ: econ_model::EconConfig {
                    budget_mode,
                    ..Default::default()
                },
                allowed_modes: modes,
                max_new_lines,
                seed,
                ..Default::default()
            };
            let mut env = transit_opt::TransitDesignEnv::new(
                world,
                &demand,
                &base,
                sim_engine::SimConfig::default(),
                None,
                opt_cfg,
                max_steps,
            )?;
            env.set_gamma(gamma);

            let stdin = std::io::stdin();
            let mut stdout = std::io::stdout().lock();
            for line in stdin.lock().lines() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<RlCmd>(&line) {
                    Ok(RlCmd::Reset) => {
                        let resp = env.reset();
                        serde_json::to_writer(&mut stdout, &resp)?;
                        writeln!(&mut stdout)?;
                        stdout.flush()?;
                    }
                    Ok(RlCmd::Step { action }) => {
                        if action < 0 || (action as usize) >= transit_opt::RL_ACTION_DIM {
                            let err = ErrorReply {
                                error: format!(
                                    "action {action} out of bounds 0..{}",
                                    transit_opt::RL_ACTION_DIM
                                ),
                            };
                            serde_json::to_writer(&mut stdout, &err)?;
                            writeln!(&mut stdout)?;
                            stdout.flush()?;
                            continue;
                        }
                        let resp = env.step(action as usize);
                        let compact = CompactStepReply {
                            obs: resp.obs,
                            action_mask: resp.action_mask,
                            reward: resp.reward,
                            terminated: resp.terminated,
                            truncated: resp.truncated,
                            score: resp.score,
                            is_feasible: resp.is_feasible,
                            within_budget: resp.within_budget,
                            step_index: resp.step_index,
                            transit_share_pct: resp.metrics.transit_share_pct,
                            avg_travel_time_min: resp.metrics.avg_travel_time_min,
                            capex_total_m: resp.economics.capex_total_m,
                            npv_net_cost_m: resp.economics.npv_net_cost_m,
                        };
                        serde_json::to_writer(&mut stdout, &compact)?;
                        writeln!(&mut stdout)?;
                        stdout.flush()?;
                    }
                    Ok(RlCmd::Close) => break,
                    Err(e) => {
                        let err = ErrorReply {
                            error: format!("invalid RL command JSON: {e}"),
                        };
                        serde_json::to_writer(&mut stdout, &err)?;
                        writeln!(&mut stdout)?;
                        stdout.flush()?;
                    }
                }
            }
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
