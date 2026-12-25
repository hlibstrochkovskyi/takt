//! Commands that the window calls, by topic.

pub mod brushes;
pub mod city;
pub mod economics;
pub mod imports;
pub mod inspect;
pub mod lines;
pub mod optimizer;
pub mod policy;
pub mod profile;
pub mod scenario;
pub mod select_link;
pub mod simulation;
mod snapshot;
mod street_offsets;
#[cfg(test)]
mod tests;

/// Runs a long computation outside of the threads that serve the window.
async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}
