//! New housing and workplaces that the user places on the map.

use crate::state::{read, write, AppState, DemandBrushEntry};
use core_types::{AccessMask, CityWorld, LonLat, MetersXY, NodeId};
use demand_gen::DemandBrush;
use serde::Deserialize;
use tauri::State;

/// Residents or jobs per km² that an intensity of 1 adds.
const UNITS_PER_KM2: f32 = 5_500.0;
/// Developments are rounded to this number of people.
const ROUND_TO: f32 = 500.0;

#[derive(Debug, Clone, Deserialize)]
pub struct AddDemandBrushRequest {
    pub lon: f64,
    pub lat: f64,
    pub radius_m: f32,
    /// "residents", "jobs" or "mixed".
    pub kind: String,
    pub intensity: f32,
}

#[tauri::command]
pub fn list_demand_brushes(state: State<'_, AppState>) -> Vec<DemandBrushEntry> {
    read(&state.demand_brushes).clone()
}

#[tauri::command]
pub fn add_demand_brush(
    req: AddDemandBrushRequest,
    state: State<'_, AppState>,
) -> Result<Vec<DemandBrushEntry>, String> {
    let world = state.world()?;
    let center = world.meta.proj.to_local(LonLat::new(req.lon, req.lat));
    let radius_m = req.radius_m.clamp(150.0, 2_500.0);
    if !has_streets(&world, center, radius_m) {
        return Err("There are no streets inside the circle.".into());
    }
    let area_km2 = std::f32::consts::PI * (radius_m / 1000.0).powi(2);
    let units = area_km2 * UNITS_PER_KM2 * req.intensity.clamp(0.5, 6.0);
    let units = rounded(units.clamp(1_000.0, 50_000.0));
    let (kind, added_residents, added_jobs) = match req.kind.as_str() {
        "jobs" => ("jobs", 0.0, units),
        "mixed" => ("mixed", rounded(units * 0.6), rounded(units * 0.6)),
        _ => ("residents", units, 0.0),
    };
    let label = match kind {
        "jobs" => format!("Jobs Hub (+{:.1}k jobs)", added_jobs / 1000.0),
        "mixed" => format!(
            "Mixed (+{:.1}k res / +{:.1}k jobs)",
            added_residents / 1000.0,
            added_jobs / 1000.0
        ),
        _ => format!("Housing (+{:.1}k res)", added_residents / 1000.0),
    };

    let mut brushes = write(&state.demand_brushes);
    let id = brushes.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
    brushes.push(DemandBrushEntry {
        id,
        label,
        kind: kind.into(),
        brush: DemandBrush {
            center,
            radius_m,
            residents_multiplier: 1.0,
            jobs_multiplier: 1.0,
            added_residents,
            added_jobs,
        },
    });
    state.demand_changed();
    Ok(brushes.clone())
}

#[tauri::command]
pub fn clear_demand_brushes(state: State<'_, AppState>) -> Vec<DemandBrushEntry> {
    let mut brushes = write(&state.demand_brushes);
    if !brushes.is_empty() {
        brushes.clear();
        state.demand_changed();
    }
    Vec::new()
}

fn rounded(units: f32) -> f32 {
    (units / ROUND_TO).round() * ROUND_TO
}

fn has_streets(world: &CityWorld, center: MetersXY, radius_m: f32) -> bool {
    let graph = &world.graph;
    let usable = AccessMask::CAR | AccessMask::WALK;
    let nodes = graph.node_xy.iter().enumerate();
    nodes
        .filter(|(_, xy)| xy.distance_sq(center) <= radius_m * radius_m)
        .any(|(node, _)| {
            let mut edges = graph.outgoing_edge_range(NodeId::new(node as u32));
            edges.any(|edge| graph.edge_access[edge].intersects(usable))
        })
}
