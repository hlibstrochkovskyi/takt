use city_ingest::CancelFlag;
use city_store::CityStore;
use core_types::CityWorld;
use std::sync::{Arc, Mutex, RwLock};

/// Shared lock-free-friendly application state.
/// Readers immediately clone `Arc<CityWorld>` and drop the read guard so heavy
/// background tasks never block interactive map queries.
pub struct AppState {
    pub store: CityStore,
    pub active_world: RwLock<Option<Arc<CityWorld>>>,
    pub active_cancel: Mutex<Option<CancelFlag>>,
}

impl AppState {
    pub fn new() -> Result<Self, String> {
        // Reserve 1 core for UI/OS responsiveness under heavy Rayon workloads
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let rayon_threads = cores.saturating_sub(1).max(1);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(rayon_threads)
            .build_global();

        let store = CityStore::open_default().map_err(|e| e.to_string())?;
        Ok(Self {
            store,
            active_world: RwLock::new(None),
            active_cancel: Mutex::new(None),
        })
    }

    pub fn current_world(&self) -> Option<Arc<CityWorld>> {
        self.active_world
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    pub fn set_world(&self, world: Arc<CityWorld>) {
        if let Ok(mut guard) = self.active_world.write() {
            *guard = Some(world);
        }
    }

    pub fn start_cancel_token(&self) -> CancelFlag {
        let token = CancelFlag::new();
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
            *guard = Some(token.clone());
        }
        token
    }

    pub fn cancel_current(&self) {
        if let Ok(guard) = self.active_cancel.lock() {
            if let Some(ref token) = *guard {
                token.cancel();
            }
        }
    }
}
