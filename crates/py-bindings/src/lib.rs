use city_store::CityStore;
use demand_gen::{generate_demand, DemandConfig};
use econ_model::{BudgetMode, EconConfig};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sim_engine::SimConfig;
use transit_model::{TransitMode, TransitNetwork};
use transit_opt::{OptimizerConfig, TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use uuid::Uuid;

fn parse_modes(modes: Option<Vec<String>>) -> PyResult<Vec<TransitMode>> {
    let Some(list) = modes else {
        return Ok(vec![
            TransitMode::Bus,
            TransitMode::Brt,
            TransitMode::Tram,
            TransitMode::Metro,
        ]);
    };
    let mut out = Vec::new();
    for raw in list {
        let m = match raw.trim().to_ascii_lowercase().as_str() {
            "bus" => TransitMode::Bus,
            "brt" => TransitMode::Brt,
            "tram" => TransitMode::Tram,
            "metro" => TransitMode::Metro,
            other => {
                return Err(PyValueError::new_err(format!(
                    "unknown transit mode '{other}' (expected bus, brt, tram, metro)"
                )));
            }
        };
        if !out.contains(&m) {
            out.push(m);
        }
    }
    if out.is_empty() {
        return Err(PyValueError::new_err(
            "allowed_modes must contain at least one mode",
        ));
    }
    Ok(out)
}

/// Native PyO3 wrapper around `transit_opt::TransitDesignEnv` for high-speed Gymnasium / PPO training.
#[pyclass]
pub struct PyTransitEnv {
    inner: TransitDesignEnv<'static>,
}

#[pymethods]
impl PyTransitEnv {
    #[new]
    #[pyo3(signature = (
        city_id=None,
        population=12000,
        max_new_lines=4,
        max_steps=8,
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
        if let Some(c) = max_capex_m {
            if !c.is_finite() || c < 0.0 {
                return Err(PyValueError::new_err("max_capex_m must be finite and >= 0"));
            }
        }
        if let Some(o) = max_opex_m {
            if !o.is_finite() || o < 0.0 {
                return Err(PyValueError::new_err("max_opex_m must be finite and >= 0"));
            }
        }
        if !gamma.is_finite() || gamma <= 0.0 || gamma > 1.0 {
            return Err(PyValueError::new_err("gamma must be in (0, 1]"));
        }
        let budget_mode = match (max_capex_m, max_opex_m) {
            (Some(c), Some(o)) => BudgetMode::RealisticBudget {
                max_capex_m: c,
                max_annual_opex_m: o,
            },
            (Some(c), None) => BudgetMode::RealisticBudget {
                max_capex_m: c,
                max_annual_opex_m: f64::INFINITY,
            },
            (None, Some(o)) => BudgetMode::RealisticBudget {
                max_capex_m: f64::INFINITY,
                max_annual_opex_m: o,
            },
            (None, None) => BudgetMode::InfiniteSandbox,
        };
        let modes = parse_modes(allowed_modes)?;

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
            econ: EconConfig {
                budget_mode,
                ..Default::default()
            },
            allowed_modes: modes,
            max_new_lines,
            seed,
            ..Default::default()
        };
        let mut env = TransitDesignEnv::new(
            world,
            &demand,
            &TransitNetwork::default(),
            SimConfig::default(),
            None,
            opt_cfg,
            max_steps,
        )
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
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

    #[pyo3(signature = (seed=None))]
    pub fn reset<'py>(
        &mut self,
        py: Python<'py>,
        seed: Option<u64>,
    ) -> PyResult<(Vec<f32>, Bound<'py, PyDict>)> {
        let _ = seed;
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
