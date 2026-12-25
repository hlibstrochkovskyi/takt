use city_ingest::CancelFlag;
use city_store::CityStore;
use core_types::CityWorld;
use demand_gen::{DemandBrush, DemandModel};
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{SimMetrics, SimOutput, SimRouterCache};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use transit_model::TransitNetwork;
use transit_opt::{MlpPolicy, ParetoAlternative};

/// Interactive land-use / demand brush placed by the user on the map.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemandBrushEntry {
    pub id: u32,
    pub label: String,
    pub kind: String, // "residents" | "jobs" | "mixed"
    pub brush: DemandBrush,
}

/// Pinned Scenario A baseline for A/B Scenario Diff comparison.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PinnedScenario {
    pub name: String,
    pub population: u32,
    pub demand_revision: u64,
    pub demand_signature: u64,
    pub trip_signature: u64,
    pub point_queues: bool,
    pub iterations: u32,
    pub completed_times: Arc<[Option<f32>]>,
    pub metrics: SimMetrics,
    pub economics: EconomicsSummary,
}

/// Revision-tagged Pareto archive so stale optimization results can NEVER be published
/// or applied across city switches or manual transit/lock edits!
#[derive(Debug, Clone, Default)]
pub struct ParetoArchive {
    pub run_id: u64,
    pub city_revision: u64,
    pub network_revision: u64,
    pub demand_revision: u64,
    pub last_applied_revision: Option<u64>,
    pub pre_opt_network: Option<TransitNetwork>,
    pub alternatives: Vec<ParetoAlternative>,
}

/// Atomic paired simulation snapshot so `world`, `demand`, and `sim` can NEVER
/// be observed mismatched across city switches or concurrent simulation runs.
#[allow(dead_code)]
pub struct SimSnapshot {
    pub run_id: u64,
    pub city_revision: u64,
    pub network_revision: u64,
    pub demand_revision: u64,
    /// Canonical hash of active demand brushes (`0` when empty) so add+clear stays matched with baseline.
    pub demand_signature: u64,
    /// `(enabled, radius_m_rounded, toll_cents)` so optimizer only reuses matching road speeds.
    pub cordon_signature: (bool, i32, i32),
    pub world: Arc<CityWorld>,
    /// Exact transit network that produced `sim`, so Baseline A pinning never mixes runs/networks.
    pub transit: Arc<TransitNetwork>,
    pub demand: Arc<DemandModel>,
    pub sim: Arc<SimOutput>,
}

/// Shared lock-free-friendly application state.
/// Readers immediately clone `Arc<...>` snapshots and drop the read guard so heavy
/// background tasks never block interactive map queries.
pub struct AppState {
    pub store: CityStore,
    pub active_world: RwLock<Option<Arc<CityWorld>>>,
    pub active_sim_snapshot: RwLock<Option<Arc<SimSnapshot>>>,
    pub active_router_cache: RwLock<Option<(u64, Arc<SimRouterCache>)>>,
    pub active_transit: RwLock<TransitNetwork>,
    pub active_pareto: RwLock<ParetoArchive>,
    pub active_policy: RwLock<Option<Arc<MlpPolicy>>>,
    pub baseline_scenario: RwLock<Option<PinnedScenario>>,
    pub demand_brushes: RwLock<Vec<DemandBrushEntry>>,
    pub active_cancel: Mutex<Option<CancelFlag>>,
    pub sim_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub opt_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub city_revision: Arc<AtomicU64>,
    pub network_revision: Arc<AtomicU64>,
    pub demand_revision: Arc<AtomicU64>,
    pub active_sim_run_id: Arc<AtomicU64>,
    pub active_opt_run_id: Arc<AtomicU64>,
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
        Ok(Self::with_store(store))
    }

    fn with_store(store: CityStore) -> Self {
        Self {
            store,
            active_world: RwLock::new(None),
            active_sim_snapshot: RwLock::new(None),
            active_router_cache: RwLock::new(None),
            active_transit: RwLock::new(TransitNetwork::default()),
            active_pareto: RwLock::new(ParetoArchive::default()),
            active_policy: RwLock::new(None),
            baseline_scenario: RwLock::new(None),
            demand_brushes: RwLock::new(Vec::new()),
            active_cancel: Mutex::new(None),
            sim_cancel: Mutex::new(None),
            opt_cancel: Mutex::new(None),
            city_revision: Arc::new(AtomicU64::new(0)),
            network_revision: Arc::new(AtomicU64::new(0)),
            demand_revision: Arc::new(AtomicU64::new(0)),
            active_sim_run_id: Arc::new(AtomicU64::new(0)),
            active_opt_run_id: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn current_demand_revision(&self) -> u64 {
        self.demand_revision.load(Ordering::SeqCst)
    }

    pub fn bump_demand_revision(&self) -> u64 {
        self.demand_revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_demand_brushes(&self) -> Vec<DemandBrush> {
        self.demand_brushes
            .read()
            .map(|g| g.iter().map(|e| e.brush).collect())
            .unwrap_or_default()
    }

    /// Canonical order-independent hash of active demand brushes (`0` when no brushes exist).
    pub fn demand_brushes_signature(brushes: &[DemandBrush]) -> u64 {
        if brushes.is_empty() {
            return 0;
        }
        let mut keys: Vec<[u32; 7]> = brushes
            .iter()
            .map(|b| {
                [
                    b.center.x.to_bits(),
                    b.center.y.to_bits(),
                    b.radius_m.to_bits(),
                    b.residents_multiplier.to_bits(),
                    b.jobs_multiplier.to_bits(),
                    b.added_residents.to_bits(),
                    b.added_jobs.to_bits(),
                ]
            })
            .collect();
        keys.sort_unstable();
        let mut h: u64 = 0xcbf29ce484222325;
        for k in keys {
            for word in k {
                h ^= word as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
        }
        if h == 0 {
            1
        } else {
            h
        }
    }

    pub fn current_revisions(&self) -> (u64, u64) {
        (
            self.city_revision.load(Ordering::SeqCst),
            self.network_revision.load(Ordering::SeqCst),
        )
    }

    pub fn bump_network_revision(&self) -> u64 {
        self.network_revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Publish an asynchronously prepared edit only if its source network is still active.
    pub fn replace_transit_if_current(
        &self,
        expected: (u64, u64),
        network: TransitNetwork,
    ) -> Result<u64, String> {
        let mut guard = self
            .active_transit
            .write()
            .map_err(|_| "transit lock poisoned")?;
        if self.current_revisions() != expected {
            return Err("The city or transit network changed. No changes were applied.".into());
        }
        *guard = network;
        Ok(self.bump_network_revision())
    }

    pub fn next_sim_run_id(&self) -> u64 {
        self.active_sim_run_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_sim_run_id(&self) -> u64 {
        self.active_sim_run_id.load(Ordering::SeqCst)
    }

    pub fn next_opt_run_id(&self) -> u64 {
        self.active_opt_run_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_opt_run_id(&self) -> u64 {
        self.active_opt_run_id.load(Ordering::SeqCst)
    }

    pub fn current_world(&self) -> Option<Arc<CityWorld>> {
        self.active_world
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    pub fn current_sim_snapshot(&self) -> Option<Arc<SimSnapshot>> {
        self.active_sim_snapshot
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }

    #[allow(dead_code)]
    pub fn current_demand(&self) -> Option<Arc<DemandModel>> {
        self.current_sim_snapshot().map(|s| Arc::clone(&s.demand))
    }

    pub fn current_sim(&self) -> Option<Arc<SimOutput>> {
        self.current_sim_snapshot().map(|s| Arc::clone(&s.sim))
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
        // Cancel any in-flight sim/opt and bump revisions so stale runs cannot publish into the new city!
        self.cancel_sim();
        self.cancel_opt();
        if let Ok(mut guard) = self.active_world.write() {
            if let Ok(mut transit) = self.active_transit.write() {
                self.city_revision.fetch_add(1, Ordering::SeqCst);
                self.bump_network_revision();
                *guard = Some(world);
                *transit = TransitNetwork::default();
            }
        }
        self.demand_revision.fetch_add(1, Ordering::SeqCst);
        self.active_sim_run_id.fetch_add(1, Ordering::SeqCst);
        self.active_opt_run_id.fetch_add(1, Ordering::SeqCst);

        // Clear stale demand/sim/router/transit/optimizer/baseline snapshots when switching cities
        if let Ok(mut g) = self.active_sim_snapshot.write() {
            *g = None;
        }
        if let Ok(mut g) = self.active_router_cache.write() {
            *g = None;
        }
        if let Ok(mut g) = self.demand_brushes.write() {
            g.clear();
        }
        if let Ok(mut g) = self.active_pareto.write() {
            *g = ParetoArchive::default();
        }
        if let Ok(mut g) = self.baseline_scenario.write() {
            *g = None;
        }
    }

    pub fn set_sim_snapshot(&self, snapshot: SimSnapshot) {
        if let Ok(mut g) = self.active_sim_snapshot.write() {
            *g = Some(Arc::new(snapshot));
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

#[test]
fn stale_import_cannot_replace_a_newer_edit_or_city() {
    let dir = std::env::temp_dir().join(format!("takt-state-{}", uuid::Uuid::new_v4()));
    let state = AppState::with_store(CityStore::open(&dir).unwrap());
    let initial = state.current_revisions();
    let edited = TransitNetwork {
        bike_access_enabled: true,
        ..Default::default()
    };
    state.replace_transit_if_current(initial, edited).unwrap();
    let after_edit = state.current_revisions();
    assert!(state
        .replace_transit_if_current(initial, TransitNetwork::default())
        .is_err());
    assert!(state.current_transit().bike_access_enabled);
    assert_eq!(state.current_revisions(), after_edit);
    state.set_world(Arc::new(core_types::synthetic::build_river_city()));
    assert!(state
        .replace_transit_if_current(after_edit, TransitNetwork::default())
        .is_err());
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}
