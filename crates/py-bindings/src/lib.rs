use city_store::CityStore;
use demand_gen::{generate_demand, DemandConfig};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sim_engine::SimConfig;
use transit_model::TransitNetwork;
use transit_opt::{OptimizerConfig, TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use uuid::Uuid;

/// Native PyO3 wrapper around `transit_opt::TransitDesignEnv` for high-speed Gymnasium / PPO training.
#[pyclass(unsendable)]
pub struct PyTransitEnv {
    inner: TransitDesignEnv,
}

#[pymethods]
impl PyTransitEnv {
    #[new]
    #[pyo3(signature = (city_id=None, population=12000, max_new_lines=4, max_steps=8, seed=42))]
    pub fn new(
        city_id: Option<String>,
        population: u32,
        max_new_lines: usize,
        max_steps: u32,
        seed: u64,
    ) -> PyResult<Self> {
        let world = match city_id {
            Some(id_str) => {
                let uid = Uuid::parse_str(&id_str)
                    .map_err(|e| PyValueError::new_err(format!("invalid city UUID: {e}")))?;
                let store = CityStore::open_default()
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                store
                    .load_city(uid)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?
            }
            None => core_types::synthetic::build_grid_city(8, 500.0),
        };
        let demand = generate_demand(
            &world,
            &DemandConfig {
                population,
                seed,
                ..Default::default()
            },
        )
        .map_err(|e| PyValueError::new_err(e.to_string()))?;

        let opt_cfg = OptimizerConfig {
            max_new_lines,
            seed,
            ..Default::default()
        };
        let env = TransitDesignEnv::new(
            world,
            &demand,
            &TransitNetwork::default(),
            SimConfig::default(),
            None,
            opt_cfg,
            max_steps,
        )
        .map_err(|e| PyValueError::new_err(e.to_string()))?;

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
        let r = self.inner.reset();
        let info = PyDict::new(py);
        info.set_item("action_mask", r.action_mask)?;
        info.set_item("baseline_score", r.baseline_score)?;
        Ok((r.obs, info))
    }

    pub fn step<'py>(
        &mut self,
        py: Python<'py>,
        action: usize,
    ) -> PyResult<(Vec<f32>, f64, bool, bool, Bound<'py, PyDict>)> {
        let s = self.inner.step(action);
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
