//! What the app keeps in memory: the active city with its network and demand, and the latest
//! results.

use city_ingest::CancelFlag;
use city_store::CityStore;
use core_types::CityWorld;
use demand_gen::{DemandBrush, DemandConfig, DemandModel};
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{SimConfig, SimMetrics, SimOutput, SimRouterCache};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use transit_model::TransitNetwork;
use transit_opt::{MlpPolicy, ParetoAlternative};

/// Change of the demand that the user placed on the map.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemandBrushEntry {
    pub id: u32,
    pub label: String,
    /// "residents", "jobs" or "mixed".
    pub kind: String,
    pub brush: DemandBrush,
}

/// Results that later simulations are compared with.
#[derive(Debug, Clone)]
pub struct PinnedScenario {
    pub name: String,
    pub demand: Arc<DemandModel>,
    pub sim_config: SimConfig,
    pub completed_times: Arc<[Option<f32>]>,
    pub metrics: SimMetrics,
    pub economics: EconomicsSummary,
}

/// Counters that grow with every change of the city, the network or the demand. Work in the
/// background may only publish its result if they have not changed since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revisions {
    pub city: u64,
    pub network: u64,
    pub demand: u64,
}

/// Proposals of the latest optimization.
#[derive(Debug, Clone, Default)]
pub struct Proposals {
    pub run_id: u64,
    pub revisions: Revisions,
    /// Revision of the network after one of the proposals was applied.
    pub applied_as: Option<u64>,
    pub previous_network: TransitNetwork,
    pub alternatives: Vec<ParetoAlternative>,
}

/// The latest simulation and everything it was computed from.
pub struct SimSnapshot {
    pub run_id: u64,
    pub revisions: Revisions,
    pub world: Arc<CityWorld>,
    pub transit: Arc<TransitNetwork>,
    pub demand: Arc<DemandModel>,
    pub sim: Arc<SimOutput>,
}

/// A day without transit, which the optimizer compares its proposals with.
#[derive(Clone)]
pub struct ReferenceDay {
    pub city: u64,
    pub demand: Arc<DemandModel>,
    pub sim: Arc<SimOutput>,
}

/// Stops the latest run of its kind.
#[derive(Default)]
pub struct CancelSlot(Mutex<Option<Arc<AtomicBool>>>);

impl CancelSlot {
    /// Cancels the previous run and returns the flag of a new one.
    pub fn start(&self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = slot.replace(Arc::clone(&flag)) {
            previous.store(true, Ordering::SeqCst);
        }
        flag
    }

    pub fn cancel(&self) {
        if let Some(flag) = &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Every lock guards a value that is replaced as a whole, so a panic of another thread cannot
/// leave it half written.
pub fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

pub fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// State shared by all commands. Long computations work on clones of the `Arc`s and hold no lock.
pub struct AppState {
    pub store: CityStore,
    pub world: RwLock<Option<Arc<CityWorld>>>,
    pub transit: RwLock<TransitNetwork>,
    pub demand_brushes: RwLock<Vec<DemandBrushEntry>>,
    pub sim_snapshot: RwLock<Option<Arc<SimSnapshot>>>,
    pub reference_day: RwLock<Option<ReferenceDay>>,
    /// Routers for the city with the given revision.
    pub router_cache: RwLock<Option<(u64, Arc<SimRouterCache>)>>,
    pub proposals: RwLock<Proposals>,
    pub policy: RwLock<Option<Arc<MlpPolicy>>>,
    pub pinned: RwLock<Option<PinnedScenario>>,
    ingest_cancel: Mutex<Option<CancelFlag>>,
    pub sim_cancel: CancelSlot,
    pub opt_cancel: CancelSlot,
    city_revision: AtomicU64,
    network_revision: AtomicU64,
    demand_revision: AtomicU64,
    sim_run: AtomicU64,
    opt_run: AtomicU64,
}

impl AppState {
    pub fn new() -> Result<Self, String> {
        // One core stays free for the window. The pool may exist already, which is fine.
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(cores.saturating_sub(1).max(1))
            .build_global();
        let store = CityStore::open_default().map_err(|e| e.to_string())?;
        Ok(Self::with_store(store))
    }

    pub fn with_store(store: CityStore) -> Self {
        Self {
            store,
            world: RwLock::default(),
            transit: RwLock::default(),
            demand_brushes: RwLock::default(),
            sim_snapshot: RwLock::default(),
            reference_day: RwLock::default(),
            router_cache: RwLock::default(),
            proposals: RwLock::default(),
            policy: RwLock::default(),
            pinned: RwLock::default(),
            ingest_cancel: Mutex::default(),
            sim_cancel: CancelSlot::default(),
            opt_cancel: CancelSlot::default(),
            city_revision: AtomicU64::new(0),
            network_revision: AtomicU64::new(0),
            demand_revision: AtomicU64::new(0),
            sim_run: AtomicU64::new(0),
            opt_run: AtomicU64::new(0),
        }
    }

    pub fn revisions(&self) -> Revisions {
        Revisions {
            city: self.city_revision.load(Ordering::SeqCst),
            network: self.network_revision.load(Ordering::SeqCst),
            demand: self.demand_revision.load(Ordering::SeqCst),
        }
    }

    pub fn network_changed(&self) -> u64 {
        self.network_revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn demand_changed(&self) {
        self.demand_revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn start_sim_run(&self) -> u64 {
        self.sim_run.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn latest_sim_run(&self) -> u64 {
        self.sim_run.load(Ordering::SeqCst)
    }

    pub fn start_opt_run(&self) -> u64 {
        self.opt_run.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn latest_opt_run(&self) -> u64 {
        self.opt_run.load(Ordering::SeqCst)
    }

    /// Cancels the previous import and returns the flag of a new one.
    pub fn start_ingest(&self) -> CancelFlag {
        let flag = CancelFlag::new();
        let mut running = self
            .ingest_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = running.replace(flag.clone()) {
            previous.cancel();
        }
        flag
    }

    pub fn cancel_ingest(&self) {
        if let Some(flag) = &*self
            .ingest_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            flag.cancel();
        }
    }

    pub fn world(&self) -> Result<Arc<CityWorld>, String> {
        read(&self.world)
            .clone()
            .ok_or_else(|| "no active city loaded".into())
    }

    pub fn network(&self) -> TransitNetwork {
        read(&self.transit).clone()
    }

    pub fn brushes(&self) -> Vec<DemandBrush> {
        read(&self.demand_brushes)
            .iter()
            .map(|entry| entry.brush)
            .collect()
    }

    pub fn latest_sim(&self) -> Option<Arc<SimSnapshot>> {
        read(&self.sim_snapshot).clone()
    }

    /// The latest simulation if nothing has changed since.
    pub fn current_sim(&self) -> Option<Arc<SimSnapshot>> {
        self.latest_sim()
            .filter(|snapshot| snapshot.revisions == self.revisions())
    }

    /// Demand with these settings, if it was generated for one of the latest runs.
    pub fn known_demand(&self, config: &DemandConfig) -> Option<Arc<DemandModel>> {
        let city = self.revisions().city;
        let of_sim = self.latest_sim().filter(|s| s.revisions.city == city);
        let of_reference = read(&self.reference_day)
            .clone()
            .filter(|day| day.city == city);
        let known = [
            of_sim.map(|s| Arc::clone(&s.demand)),
            of_reference.map(|day| day.demand),
        ];
        known
            .into_iter()
            .flatten()
            .find(|demand| demand.config == *config)
    }

    /// The day without transit, if it was simulated with this demand and these settings.
    pub fn known_reference(
        &self,
        demand: &DemandConfig,
        config: &SimConfig,
    ) -> Option<Arc<SimOutput>> {
        let day = read(&self.reference_day).clone()?;
        let same = day.city == self.revisions().city
            && day.demand.config == *demand
            && same_day_without_transit(&day.sim.config, config);
        same.then_some(day.sim)
    }

    /// Replaces the city and forgets everything that belongs to the old one.
    pub fn set_world(&self, world: Arc<CityWorld>) {
        self.sim_cancel.cancel();
        self.opt_cancel.cancel();
        {
            let mut active = write(&self.world);
            let mut transit = write(&self.transit);
            self.city_revision.fetch_add(1, Ordering::SeqCst);
            self.network_changed();
            *active = Some(world);
            *transit = TransitNetwork::default();
        }
        self.demand_changed();
        self.start_sim_run();
        self.start_opt_run();
        *write(&self.sim_snapshot) = None;
        *write(&self.reference_day) = None;
        *write(&self.router_cache) = None;
        write(&self.demand_brushes).clear();
        *write(&self.proposals) = Proposals::default();
        *write(&self.pinned) = None;
    }

    /// Replaces the network unless it or the city changed since `expected` and returns its new
    /// revision.
    pub fn replace_network(
        &self,
        expected: Revisions,
        network: TransitNetwork,
    ) -> Result<u64, String> {
        let mut active = write(&self.transit);
        let now = self.revisions();
        if (now.city, now.network) != (expected.city, expected.network) {
            return Err("The city or transit network changed. No changes were applied.".into());
        }
        *active = network;
        Ok(self.network_changed())
    }
}

/// Without transit, fares make no difference, nor does the number of trips shown on the map.
fn same_day_without_transit(a: &SimConfig, b: &SimConfig) -> bool {
    let a = SimConfig {
        max_visual_trips: b.max_visual_trips,
        transit_fare_usd: b.transit_fare_usd,
        ..a.clone()
    };
    a == *b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_import_cannot_replace_a_newer_edit_or_city() {
        let dir = std::env::temp_dir().join(format!("takt-state-{}", uuid::Uuid::new_v4()));
        let state = AppState::with_store(CityStore::open(&dir).unwrap());
        let start = state.revisions();
        let edited = TransitNetwork {
            bike_access_enabled: true,
            ..Default::default()
        };
        state.replace_network(start, edited).unwrap();
        let after_edit = state.revisions();
        assert!(state
            .replace_network(start, TransitNetwork::default())
            .is_err());
        assert!(state.network().bike_access_enabled);
        assert_eq!(state.revisions(), after_edit);

        state.set_world(Arc::new(core_types::synthetic::build_river_city()));
        assert!(state
            .replace_network(after_edit, TransitNetwork::default())
            .is_err());
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_reference_day_is_reused_for_other_fares_but_not_for_other_tolls() {
        let day = SimConfig::default();
        let other_fare = SimConfig {
            transit_fare_usd: 3.0,
            max_visual_trips: 0,
            ..day.clone()
        };
        let toll = SimConfig {
            cordon_toll_usd: 5.0,
            ..day.clone()
        };
        assert!(same_day_without_transit(&day, &other_fare));
        assert!(!same_day_without_transit(&day, &toll));
    }

    #[test]
    fn a_new_run_cancels_the_previous_one() {
        let slot = CancelSlot::default();
        let first = slot.start();
        let second = slot.start();
        assert!(first.load(Ordering::SeqCst) && !second.load(Ordering::SeqCst));
        slot.cancel();
        assert!(second.load(Ordering::SeqCst));
    }
}
