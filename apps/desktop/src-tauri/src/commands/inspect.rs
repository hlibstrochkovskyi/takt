//! The day of a single person, and the report of the results.

use super::in_background;
use crate::state::{AppState, SimSnapshot};
use serde::Serialize;
use sim_engine::SECONDS_PER_DAY;
use tauri::State;

#[derive(Debug, Clone, Serialize)]
pub struct AgentLegDto {
    pub trip_id: u32,
    pub purpose: String,
    pub departure_s: u32,
    pub duration_min: f32,
    pub mode: String,
    pub origin_xy: [f32; 2],
    pub dest_xy: [f32; 2],
    pub distance_km: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentTourDto {
    pub agent_id: u32,
    pub selected_trip_id: u32,
    pub primary_mode: String,
    pub total_daily_travel_min: f32,
    pub legs: Vec<AgentLegDto>,
}

/// All trips of the person who makes the given trip.
#[tauri::command]
pub async fn inspect_agent(
    trip_id: u32,
    state: State<'_, AppState>,
) -> Result<Option<AgentTourDto>, String> {
    let Some(run) = state.latest_sim() else {
        return Ok(None);
    };
    in_background(move || day_of(&run, trip_id)).await
}

fn day_of(run: &SimSnapshot, trip_id: u32) -> Option<AgentTourDto> {
    let agent = *run.demand.trips.agent_id.get(trip_id as usize)?;
    let trips = run.demand.trips.agent_id.iter().enumerate();
    let mut legs: Vec<AgentLegDto> = trips
        .filter(|(_, other)| **other == agent)
        .map(|(trip, _)| leg(run, trip))
        .collect();
    legs.sort_by_key(|leg| leg.departure_s);
    Some(AgentTourDto {
        agent_id: agent.0,
        selected_trip_id: trip_id,
        primary_mode: mode_name(run.sim.xray.trip_mode[trip_id as usize]).into(),
        total_daily_travel_min: legs.iter().map(|leg| leg.duration_min).sum(),
        legs,
    })
}

fn leg(run: &SimSnapshot, trip: usize) -> AgentLegDto {
    let trips = &run.demand.trips;
    let results = &run.sim.xray;
    let node = |id: core_types::NodeId| run.world.graph.node_xy[id.as_usize()];
    let (origin, dest) = (node(trips.origin_node[trip]), node(trips.dest_node[trip]));
    let mode = mode_name(results.trip_mode[trip]);
    let mode = if mode == UNREACHABLE {
        mode.into()
    } else if results.departure_s[trip] >= SECONDS_PER_DAY {
        "Deferred".into()
    } else if !results.completed[trip] {
        format!("{mode} · in progress")
    } else {
        mode.into()
    };
    AgentLegDto {
        trip_id: trip as u32,
        purpose: format!("{:?}", trips.kind[trip]),
        departure_s: results.departure_s[trip].min(SECONDS_PER_DAY),
        duration_min: results.trip_duration_s[trip] / 60.0,
        mode,
        origin_xy: [origin.x, origin.y],
        dest_xy: [dest.x, dest.y],
        distance_km: origin.distance_to(dest) / 1000.0,
    }
}

const UNREACHABLE: &str = "Unreachable";

fn mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "Car",
        1 => "Walk",
        2 => "Transit",
        3 => "Bike",
        _ => UNREACHABLE,
    }
}

#[tauri::command]
pub async fn save_html_report(path: String, html: String) -> Result<(), String> {
    in_background(move || {
        std::fs::write(path, html).map_err(|e| format!("failed to save report: {e}"))
    })
    .await?
}
