use crate::args::{CityArgs, DemandArgs};
use crate::Result;
use city_store::CityStore;
use clap::Args;
use core_types::CityWorld;
use sim_engine::{FastEvalContext, SimConfig};
use transit_model::TransitMode;
use transit_opt::{discover_corridors, CorridorRoutes};

#[derive(Args)]
pub struct InspectArgs {
    #[command(flatten)]
    city: CityArgs,
    #[command(flatten)]
    demand: DemandArgs,
    /// Also list the hubs and in how many corridors each mode could run.
    #[arg(long)]
    corridors: bool,
}

pub fn list(store: &CityStore) -> Result {
    let cities = store.list_cities()?;
    if cities.is_empty() {
        println!("No cities in {}", store.root().display());
    }
    for c in cities {
        println!(
            "{} | {:<24} | {:>7.2} km² | {:>6} nodes {:>6} edges {:>6} buildings | {:>6.2} MB",
            c.id,
            c.name,
            c.area_km2,
            c.num_nodes,
            c.num_edges,
            c.num_buildings,
            c.file_size_bytes as f64 / 1048576.0
        );
    }
    Ok(())
}

pub fn inspect(store: &CityStore, args: InspectArgs) -> Result {
    let world = args.city.load_real(store)?;
    let (graph, dem) = (&world.graph, &world.dem);
    let steep = graph
        .edge_max_grade_pct
        .iter()
        .filter(|&&grade| grade > 6.0)
        .count();
    println!(
        "{} ({}), {:.2} km²",
        world.meta.name, world.meta.id, world.meta.area_km2
    );
    println!(
        "Streets: {} nodes, {} directed edges, {steep} steeper than 6 %",
        graph.num_nodes(),
        graph.num_edges()
    );
    println!(
        "Terrain: {}x{} cells of {:.1} m, {:.1} to {:.1} m high",
        dem.cols, dem.rows, dem.cell_size_m, dem.min_elev_m, dem.max_elev_m
    );
    println!(
        "{} buildings, {} places, {} water bodies, {} gateways",
        world.buildings.len(),
        world.pois.len(),
        world.water_bodies.len(),
        world.gateways.len()
    );
    if args.corridors {
        print_corridors(&world, &args.demand)?;
    }
    Ok(())
}

fn print_corridors(world: &CityWorld, demand: &DemandArgs) -> Result {
    const COUNT: usize = 128;
    let demand = demand.generate(world)?;
    let evaluator = FastEvalContext::build(world, &demand, SimConfig::default(), None);
    let flows = evaluator.car_desire_flows();
    let (corridors, hubs) = discover_corridors(world, &demand, Some(&flows), COUNT);
    for (hub, i) in hubs.iter().zip(1..) {
        let place = world.meta.proj.to_lon_lat(*hub);
        println!("Hub {i}: {:.5}, {:.5}", place.lat, place.lon);
    }
    let routes = CorridorRoutes::build(world, &demand, &corridors, &TransitMode::ALL);
    println!("{} corridors", corridors.len());
    for mode in TransitMode::ALL {
        let suitable = corridors.iter().filter(|c| c.role.allows(mode)).count();
        let lines: Vec<_> = (0..corridors.len())
            .filter_map(|c| routes.get(c, mode))
            .collect();
        let km = lines.iter().map(|line| line.length_m).sum::<f32>() / 1000.0;
        println!(
            "  {mode:?}: {} of {suitable} suitable corridors can be built, {:.1} km on average",
            lines.len(),
            km / lines.len().max(1) as f32
        );
    }
    Ok(())
}
