mod binary;
mod commands;
mod state;

use commands::*;
use state::AppState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let state = AppState::new().expect("failed to open the city store");
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            city::list_cities,
            city::load_city,
            city::delete_city,
            city::cancel_ingest,
            city::fetch_city_bbox,
            city::import_city_pbf,
            city::load_demo_city,
            city::get_roads_bin,
            city::sample_elevation,
            simulation::run_simulation,
            simulation::cancel_simulation,
            simulation::get_edge_loads_bin,
            simulation::get_trajectories_bin,
            lines::get_transit_network,
            lines::add_transit_line,
            lines::update_transit_line,
            lines::delete_transit_line,
            lines::add_depot,
            lines::delete_depot,
            lines::clear_transit,
            lines::set_transit_access_options,
            imports::import_gtfs_cmd,
            imports::import_osm_transit_cmd,
            profile::get_line_vertical_profile,
            profile::compute_isochrone_cmd,
            economics::evaluate_transit_economics,
            optimizer::run_optimizer_cmd,
            optimizer::cancel_optimizer,
            optimizer::apply_pareto_solution,
            optimizer::restore_pre_optimizer_network,
            scenario::pin_scenario_baseline,
            scenario::clear_scenario_baseline,
            scenario::get_scenario_diff,
            policy::load_rl_policy,
            policy::clear_rl_policy,
            policy::get_rl_policy_status,
            brushes::list_demand_brushes,
            brushes::add_demand_brush,
            brushes::clear_demand_brushes,
            select_link::select_link_analysis,
            inspect::inspect_agent,
            inspect::save_html_report,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
