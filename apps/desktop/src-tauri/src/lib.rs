mod binary;
mod commands;
mod state;

use state::AppState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let app_state = AppState::new().expect("failed to initialize AppState");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            commands::list_cities,
            commands::load_city,
            commands::delete_city,
            commands::cancel_ingest,
            commands::fetch_city_bbox,
            commands::import_city_pbf,
            commands::load_demo_city,
            commands::get_roads_bin,
            commands::run_simulation,
            commands::cancel_simulation,
            commands::get_edge_loads_bin,
            commands::get_trajectories_bin,
            commands::sample_elevation,
            commands::get_transit_network,
            commands::add_transit_line,
            commands::update_transit_line,
            commands::delete_transit_line,
            commands::add_depot,
            commands::delete_depot,
            commands::clear_transit,
            commands::import_gtfs_cmd,
            commands::import_osm_transit_cmd,
            commands::set_transit_access_options,
            commands::get_line_vertical_profile,
            commands::compute_isochrone_cmd,
            commands::evaluate_transit_economics,
            commands::run_optimizer_cmd,
            commands::cancel_optimizer,
            commands::apply_pareto_solution,
            commands::restore_pre_optimizer_network,
            commands::pin_scenario_baseline,
            commands::clear_scenario_baseline,
            commands::get_scenario_diff,
            commands::load_rl_policy,
            commands::clear_rl_policy,
            commands::get_rl_policy_status,
            commands::list_demand_brushes,
            commands::add_demand_brush,
            commands::clear_demand_brushes,
            commands::select_link_analysis,
            commands::inspect_agent,
            commands::save_html_report,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
