use city_ingest::CancelFlag;
use city_store::CityStore;
use core_types::CityWorld;
use demand_gen::DemandModel;
use econ_model::EconomicsSummary;
use sim_engine::{SimMetrics, SimOutput};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use transit_model::TransitNetwork;
use transit_opt::{MlpPolicy, ParetoAlternative};

/// Pinned Scenario A baseline for A/B Scenario Diff comparison.
#[derive(Debug, Clone)]
pub struct PinnedScenario {
    pub name: String,
    pub metrics: SimMetrics,
    pub economics: EconomicsSummary,
}

/// Shared lock-free-friendly application state.
/// Readers immediately clone `Arc<...>` snapshots and drop the read guard so heavy
/// background tasks never block interactive map queries.
pub struct AppState {
    pub store: CityStore,
    pub active_world: RwLock<Option<Arc<CityWorld>>>,
    pub active_demand: RwLock<Option<Arc<DemandModel>>>,
    pub active_sim: RwLock<Option<Arc<SimOutput>>>,
    pub active_transit: RwLock<TransitNetwork>,
    pub active_pareto: RwLock<Vec<ParetoAlternative>>,
    pub active_policy: RwLock<Option<Arc<MlpPolicy>>>,
    pub baseline_scenario: RwLock<Option<PinnedScenario>>,
    pub active_cancel: Mutex<Option<CancelFlag>>,
    pub sim_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub opt_cancel: Mutex<Option<Arc<AtomicBool>>>,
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
            active_demand: RwLock::new(None),
            active_sim: RwLock::new(None),
            active_transit: RwLock::new(TransitNetwork::default()),
            active_pareto: RwLock::new(Vec::new()),
            active_policy: RwLock::new(None),
            baseline_scenario: RwLock::new(None),
            active_cancel: Mutex::new(None),
            sim_cancel: Mutex::new(None),
            opt_cancel: Mutex::new(None),
        })
    }

    pub fn current_world(&self) -> Option<Arc<CityWorld>> {
        self.active_world
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    pub fn current_demand(&self) -> Option<Arc<DemandModel>> {
        self.active_demand
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    pub fn current_sim(&self) -> Option<Arc<SimOutput>> {
        self.active_sim
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    pub fn current_transit(&self) -> TransitNetwork {
        self.active_transit
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn current_policy(&self) -> Option<Arc<MlpPolicy>> {
        self.active_policy
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(Arc::clone))
    }

    pub fn set_world(&self, world: Arc<CityWorld>) {
        if let Ok(mut guard) = self.active_world.write() {
            *guard = Some(world);
        }
        // Clear stale demand/sim/transit/optimizer/baseline snapshots when switching cities
        if let Ok(mut g) = self.active_demand.write() {
            *g = None;
        }
        if let Ok(mut g) = self.active_sim.write() {
            *g = None;
        }
        if let Ok(mut g) = self.active_transit.write() {
            *g = TransitNetwork::default();
        }
        if let Ok(mut g) = self.active_pareto.write() {
            g.clear();
        }
        if let Ok(mut g) = self.baseline_scenario.write() {
            *g = None;
        }
    }

    pub fn set_simulation(&self, demand: Arc<DemandModel>, sim: Arc<SimOutput>) {
        if let Ok(mut g) = self.active_demand.write() {
            *g = Some(demand);
        }
        if let Ok(mut g) = self.active_sim.write() {
            *g = Some(sim);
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

    pub fn start_sim_cancel(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.sim_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.store(true, Ordering::SeqCst);
            }
            *guard = Some(Arc::clone(&token));
        }
        token
    }

    pub fn cancel_sim(&self) {
        if let Ok(guard) = self.sim_cancel.lock() {
            if let Some(ref token) = *guard {
                token.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn start_opt_cancel(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.opt_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.store(true, Ordering::SeqCst);
            }
            *guard = Some(Arc::clone(&token));
        }
        token
    }

    pub fn cancel_opt(&self) {
        if let Ok(guard) = self.opt_cancel.lock() {
            if let Some(ref token) = *guard {
                token.store(true, Ordering::SeqCst);
            }
        }
    }
}
