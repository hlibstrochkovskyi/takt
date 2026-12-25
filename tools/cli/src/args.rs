//! Arguments that several commands share.

use crate::Result;
use city_store::{load_city_bundle, CityStore};
use clap::Args;
use core_types::CityWorld;
use demand_gen::{estimate_realistic_population, generate_demand, DemandConfig, DemandModel};
use econ_model::{BudgetMode, EconConfig};
use std::path::PathBuf;
use transit_model::TransitMode;
use uuid::Uuid;

#[derive(Args)]
pub struct CityArgs {
    /// Id of an imported city, see `list`.
    #[arg(long, conflicts_with = "bundle")]
    id: Option<Uuid>,
    /// Exported .city file.
    #[arg(long)]
    bundle: Option<PathBuf>,
}

impl CityArgs {
    /// Falls back to `synthetic` if no city was chosen.
    pub fn load(&self, store: &CityStore, synthetic: fn() -> CityWorld) -> Result<CityWorld> {
        Ok(match (&self.bundle, self.id) {
            (Some(path), _) => load_city_bundle(path)?,
            (_, Some(id)) => store.load_city(id)?,
            _ => synthetic(),
        })
    }

    pub fn load_real(&self, store: &CityStore) -> Result<CityWorld> {
        if self.id.is_none() && self.bundle.is_none() {
            return Err("choose a city with --id or --bundle".into());
        }
        self.load(store, || unreachable!("a city was chosen"))
    }
}

#[derive(Args)]
pub struct DemandArgs {
    /// Residents, by default estimated from the buildings.
    #[arg(long)]
    population: Option<u32>,
    #[arg(long, default_value_t = 42)]
    pub seed: u64,
}

impl DemandArgs {
    pub fn generate(&self, world: &CityWorld) -> Result<DemandModel> {
        self.generate_with_seed(world, self.seed)
    }

    pub fn generate_with_seed(&self, world: &CityWorld, seed: u64) -> Result<DemandModel> {
        let population = self
            .population
            .unwrap_or_else(|| estimate_realistic_population(world));
        let config = DemandConfig {
            population,
            seed,
            ..Default::default()
        };
        let demand = generate_demand(world, &config)?;
        eprintln!(
            "{}: {population} residents, {} trips, one in {} simulated",
            world.meta.name,
            demand.trips.len() * demand.trips.agent_scale as usize,
            demand.trips.agent_scale
        );
        Ok(demand)
    }
}

#[derive(Args)]
pub struct DesignArgs {
    /// Largest number of new lines.
    #[arg(long, default_value_t = 6)]
    pub max_new_lines: usize,
    /// Limit on the investment in million USD.
    #[arg(long)]
    max_capex_m: Option<f64>,
    /// Limit on the annual operating cost after fares in million USD.
    #[arg(long)]
    max_opex_m: Option<f64>,
    #[arg(long, value_delimiter = ',', default_value = "bus,brt,tram,metro")]
    pub allowed_modes: Vec<TransitMode>,
}

impl DesignArgs {
    pub fn econ(&self) -> Result<EconConfig> {
        let budget_mode = BudgetMode::from_limits(self.max_capex_m, self.max_opex_m)
            .ok_or("the limits of the budget must not be negative")?;
        Ok(EconConfig {
            budget_mode,
            ..Default::default()
        })
    }
}
