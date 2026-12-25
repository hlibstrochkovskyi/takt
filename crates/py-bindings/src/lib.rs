//! Python module with the environment for reinforcement learning.

use city_store::CityStore;
use demand_gen::{generate_demand, DemandConfig};
use econ_model::{BudgetMode, EconConfig};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sim_engine::SimConfig;
use std::fmt::Display;
use transit_model::{TransitMode, TransitNetwork};
use transit_opt::{OptimizerConfig, TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use uuid::Uuid;

fn value_error(error: impl Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

/// The same environment as `urban-cli rl-server`, without a second process.
#[pyclass]
pub struct PyTransitEnv {
    inner: TransitDesignEnv<'static>,
}

#[pymethods]
impl PyTransitEnv {
    #[new]
    #[pyo3(signature = (
        city_id=None,
        population=30000,
        max_new_lines=6,
        max_steps=16,
        seed=42,
        max_capex_m=None,
        max_opex_m=None,
        allowed_modes=None,
        gamma=1.0
    ))]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        city_id: Option<String>,
        population: u32,
        max_new_lines: usize,
        max_steps: u32,
        seed: u64,
        max_capex_m: Option<f64>,
        max_opex_m: Option<f64>,
        allowed_modes: Option<Vec<String>>,
        gamma: f64,
    ) -> PyResult<Self> {
        if !(gamma > 0.0 && gamma <= 1.0) {
            return Err(value_error("gamma must be in (0, 1]"));
        }
        let budget_mode = BudgetMode::from_limits(max_capex_m, max_opex_m)
            .ok_or_else(|| value_error("the limits of the budget must not be negative"))?;
        let allowed_modes = match allowed_modes {
            Some(names) => names
                .iter()
                .map(|name| name.parse().map_err(value_error))
                .collect::<PyResult<Vec<TransitMode>>>()?,
            None => TransitMode::ALL.to_vec(),
        };
        let world = match city_id {
            Some(id) => {
                let id = Uuid::parse_str(&id).map_err(value_error)?;
                let store = CityStore::open_default().map_err(value_error)?;
                store.load_city(id).map_err(value_error)?
            }
            None => core_types::synthetic::build_grid_city(8, 500.0),
        };
        let demand_config = DemandConfig {
            population,
            seed,
            ..Default::default()
        };
        let demand = generate_demand(&world, &demand_config).map_err(value_error)?;
        let config = OptimizerConfig {
            econ: EconConfig {
                budget_mode,
                ..Default::default()
            },
            allowed_modes,
            max_new_lines,
            seed,
            ..Default::default()
        };
        let (network, sim) = (TransitNetwork::default(), SimConfig::default());
        let mut env =
            TransitDesignEnv::new(world, &demand, &network, &sim, None, &config, max_steps)
                .map_err(value_error)?;
        env.set_gamma(gamma);

        Ok(Self { inner: env })
    }

    #[getter]
    pub fn obs_dim(&self) -> usize {
        RL_OBS_DIM
    }

    #[getter]
    pub fn action_dim(&self) -> usize {
        RL_ACTION_DIM
    }

    pub fn reset<'py>(&mut self, py: Python<'py>) -> PyResult<(Vec<f32>, Bound<'py, PyDict>)> {
        let r = py.allow_threads(|| self.inner.reset());
        let info = PyDict::new(py);
        info.set_item("action_mask", r.action_mask)?;
        info.set_item("baseline_score", r.baseline_score)?;
        info.set_item("obs_dim", r.obs_dim)?;
        info.set_item("action_dim", r.action_dim)?;
        Ok((r.obs, info))
    }

    pub fn step<'py>(
        &mut self,
        py: Python<'py>,
        action: i64,
    ) -> PyResult<(Vec<f32>, f64, bool, bool, Bound<'py, PyDict>)> {
        if action < 0 || (action as usize) >= RL_ACTION_DIM {
            return Err(PyValueError::new_err(format!(
                "action {action} out of bounds 0..{RL_ACTION_DIM}"
            )));
        }
        let s = py.allow_threads(|| self.inner.step(action as usize));
        let info = PyDict::new(py);
        info.set_item("action_mask", s.action_mask)?;
        info.set_item("score", s.score)?;
        info.set_item("is_feasible", s.is_feasible)?;
        info.set_item("within_budget", s.within_budget)?;
        info.set_item("transit_share_pct", s.metrics.transit_share_pct)?;
        info.set_item("avg_travel_time_min", s.metrics.avg_travel_time_min)?;
        info.set_item("capex_total_m", s.economics.capex_total_m)?;
        info.set_item("npv_net_cost_m", s.economics.npv_net_cost_m)?;
        Ok((s.obs, s.reward, s.terminated, s.truncated, info))
    }
}

#[pymodule]
fn urban_mobility_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyTransitEnv>()?;
    m.add("OBS_DIM", RL_OBS_DIM)?;
    m.add("ACTION_DIM", RL_ACTION_DIM)?;
    Ok(())
}
