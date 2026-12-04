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
            commands::get_roads_bin,
            commands::run_simulation,
            commands::cancel_simulation,
            commands::get_edge_loads_bin,
            commands::get_trajectories_bin,
            commands::sample_elevation,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
