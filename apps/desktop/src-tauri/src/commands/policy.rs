//! A trained policy that proposes networks to the optimizer.

use super::{in_background, text};
use crate::state::{read, write, AppState};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;
use transit_opt::{MlpPolicy, PolicySummary};

#[tauri::command]
pub async fn load_rl_policy(
    path: String,
    state: State<'_, AppState>,
) -> Result<PolicySummary, String> {
    let path = PathBuf::from(path);
    let policy = in_background(move || MlpPolicy::load_from_path(&path).map_err(text)).await??;
    let summary = policy.summary();
    *write(&state.policy) = Some(Arc::new(policy));
    Ok(summary)
}

#[tauri::command]
pub fn clear_rl_policy(state: State<'_, AppState>) {
    *write(&state.policy) = None;
}

#[tauri::command]
pub fn get_rl_policy_status(state: State<'_, AppState>) -> Option<PolicySummary> {
    read(&state.policy).as_ref().map(|policy| policy.summary())
}
