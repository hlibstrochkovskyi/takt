use super::is_in_water;
use core_types::{CityWorld, MetersXY};
use demand_gen::DemandModel;
use transit_model::estimate_depot_land_multiplier;

/// Dry place for a depot and its land price relative to the outskirts.
#[derive(Debug, Clone, Copy)]
pub struct DepotSite {
    pub xy: MetersXY,
    pub land_cost_mult: f32,
}

fn sites(world: &CityWorld, places: impl Iterator<Item = MetersXY>) -> Vec<DepotSite> {
    places
        .filter(|&xy| !is_in_water(world, xy))
        .map(|xy| DepotSite {
            xy,
            land_cost_mult: estimate_depot_land_multiplier(world, xy),
        })
        .collect()
}

/// The cheapest sites among the centres of the zones.
pub fn demand_depot_sites(world: &CityWorld, demand: &DemandModel) -> Vec<DepotSite> {
    const LIMIT: usize = 48;
    let mut found = sites(world, demand.patterns.zones.iter().map(|z| z.center_xy));
    if found.is_empty() {
        found = road_depot_sites(world);
    }
    found.sort_by(|a, b| a.land_cost_mult.total_cmp(&b.land_cost_mult));
    found.truncate(LIMIT);
    found
}

/// Sites along the roads, for cities without demand.
pub fn road_depot_sites(world: &CityWorld) -> Vec<DepotSite> {
    let nodes = &world.graph.node_xy;
    let found = sites(
        world,
        nodes.iter().step_by((nodes.len() / 128).max(1)).copied(),
    );
    if !found.is_empty() {
        return found;
    }
    let dry = nodes.iter().copied().find(|&xy| !is_in_water(world, xy));
    sites(world, dry.into_iter())
}

/// Site with the best trade-off between land price and distance from `anchor`. Depots that are
/// built together take the `rank`-th best to stay apart.
pub fn pick_depot_site_near(sites: &[DepotSite], anchor: MetersXY, rank: usize) -> MetersXY {
    /// Extra land price that is worth avoiding one kilometre of empty runs.
    const PRICE_PER_KM: f32 = 0.45;
    const CHOICES: usize = 4;
    let cost = |s: &DepotSite| s.land_cost_mult + PRICE_PER_KM * s.xy.distance_to(anchor) / 1000.0;
    let mut ranked: Vec<&DepotSite> = sites.iter().collect();
    ranked.sort_by(|a, b| cost(a).total_cmp(&cost(b)));
    match ranked.len().min(CHOICES) {
        0 => MetersXY::new(0.0, 0.0),
        choices => ranked[rank % choices].xy,
    }
}
