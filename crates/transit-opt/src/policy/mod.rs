//! Small neural networks that a policy learned with `python/urban_rl` consists of.

mod onnx;
#[cfg(test)]
mod tests;

pub use onnx::parse_onnx_mlp;

use crate::config::OptError;
use crate::design::Genome;
use crate::rl_env::{TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use demand_gen::SplitMix64;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_POLICY_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MLP_LAYERS: usize = 8;
const MAX_LAYER_WIDTH: usize = 2048;
const MAX_TOTAL_PARAMS: usize = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activation {
    Linear,
    Relu,
    Tanh,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DenseLayer {
    pub in_dim: usize,
    pub out_dim: usize,
    /// Row-major weights `[out_dim * in_dim]`.
    pub weights: Vec<f32>,
    /// Bias vector `[out_dim]`.
    pub bias: Vec<f32>,
    pub activation: Activation,
}

impl DenseLayer {
    pub fn validate(&self) -> Result<(), OptError> {
        if self.in_dim == 0
            || self.out_dim == 0
            || self.in_dim > MAX_LAYER_WIDTH
            || self.out_dim > MAX_LAYER_WIDTH
        {
            return Err(OptError::InvalidConfig(format!(
                "invalid MLP layer dimensions {}x{}",
                self.in_dim, self.out_dim
            )));
        }
        let expected_w = self
            .in_dim
            .checked_mul(self.out_dim)
            .ok_or_else(|| OptError::InvalidConfig("MLP layer weight count overflow".into()))?;
        if self.weights.len() != expected_w || self.bias.len() != self.out_dim {
            return Err(OptError::InvalidConfig(format!(
                "MLP weight/bias length mismatch for {}x{} layer",
                self.in_dim, self.out_dim
            )));
        }
        if self.weights.iter().any(|w| !w.is_finite()) || self.bias.iter().any(|b| !b.is_finite()) {
            return Err(OptError::InvalidConfig(
                "MLP layer contains non-finite weights or biases".into(),
            ));
        }
        Ok(())
    }

    pub fn forward(&self, input: &[f32]) -> Result<Vec<f32>, OptError> {
        if input.len() != self.in_dim {
            return Err(OptError::InvalidConfig(format!(
                "MLP layer expected input len {}, got {}",
                self.in_dim,
                input.len()
            )));
        }
        let expected_w = self
            .in_dim
            .checked_mul(self.out_dim)
            .ok_or_else(|| OptError::InvalidConfig("MLP layer dimension overflow".into()))?;
        if self.weights.len() != expected_w || self.bias.len() != self.out_dim {
            return Err(OptError::InvalidConfig(
                "MLP layer weight/bias storage corrupted".into(),
            ));
        }

        let mut out = vec![0.0f32; self.out_dim];
        for o in 0..self.out_dim {
            let row = &self.weights[o * self.in_dim..(o + 1) * self.in_dim];
            let mut acc = self.bias[o];
            for i in 0..self.in_dim {
                acc += row[i] * input[i];
            }
            let val = match self.activation {
                Activation::Linear => acc,
                Activation::Relu => acc.max(0.0),
                Activation::Tanh => acc.tanh(),
            };
            if !val.is_finite() {
                return Err(OptError::InvalidConfig(
                    "MLP forward pass produced non-finite activation/logit".into(),
                ));
            }
            out[o] = val;
        }
        Ok(out)
    }
}

/// Description of a loaded policy for the user interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicySummary {
    pub name: String,
    pub format: String,
    pub obs_dim: usize,
    pub action_dim: usize,
    pub layer_dims: Vec<usize>,
    pub total_params: usize,
}

/// Multi-layer perceptron from an `.onnx` file or from exported weights in a `.json` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlpPolicy {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub format: String,
    pub layers: Vec<DenseLayer>,
}

impl MlpPolicy {
    pub fn validate(&self) -> Result<(), OptError> {
        if self.layers.is_empty() || self.layers.len() > MAX_MLP_LAYERS {
            return Err(OptError::InvalidConfig(format!(
                "policy must have 1..={MAX_MLP_LAYERS} layers, got {}",
                self.layers.len()
            )));
        }
        let mut total_params = 0usize;
        for (idx, layer) in self.layers.iter().enumerate() {
            layer.validate()?;
            total_params = total_params
                .checked_add(layer.weights.len())
                .and_then(|v| v.checked_add(layer.bias.len()))
                .ok_or_else(|| OptError::InvalidConfig("policy parameter count overflow".into()))?;
            if total_params > MAX_TOTAL_PARAMS {
                return Err(OptError::InvalidConfig(format!(
                    "policy parameter count {total_params} exceeds {MAX_TOTAL_PARAMS} limit"
                )));
            }
            if idx == 0 && layer.in_dim != RL_OBS_DIM {
                return Err(OptError::InvalidConfig(format!(
                    "policy input dim {} != expected RL_OBS_DIM ({RL_OBS_DIM})",
                    layer.in_dim
                )));
            }
            if idx > 0 && layer.in_dim != self.layers[idx - 1].out_dim {
                return Err(OptError::InvalidConfig(format!(
                    "policy layer {idx} input dim {} != previous output dim {}",
                    layer.in_dim,
                    self.layers[idx - 1].out_dim
                )));
            }
        }
        let last_out = self.layers.last().unwrap().out_dim;
        if last_out != RL_ACTION_DIM {
            return Err(OptError::InvalidConfig(format!(
                "policy output dim {last_out} != expected RL_ACTION_DIM ({RL_ACTION_DIM})"
            )));
        }
        Ok(())
    }

    pub fn summary(&self) -> PolicySummary {
        let mut layer_dims = Vec::with_capacity(self.layers.len() + 1);
        if let Some(first) = self.layers.first() {
            layer_dims.push(first.in_dim);
        }
        let mut total_params = 0usize;
        for l in &self.layers {
            layer_dims.push(l.out_dim);
            total_params += l.weights.len() + l.bias.len();
        }
        PolicySummary {
            name: self.name.clone(),
            format: self.format.clone(),
            obs_dim: self.layers.first().map(|l| l.in_dim).unwrap_or(0),
            action_dim: self.layers.last().map(|l| l.out_dim).unwrap_or(0),
            layer_dims,
            total_params,
        }
    }

    /// Loads a policy from an `.onnx` or `.json` file.
    pub fn load_from_path(path: &Path) -> Result<Self, OptError> {
        let file = File::open(path).map_err(|e| {
            OptError::InvalidConfig(format!("failed to open policy '{}': {e}", path.display()))
        })?;
        let meta = file.metadata().map_err(|e| {
            OptError::InvalidConfig(format!("failed to stat policy '{}': {e}", path.display()))
        })?;
        if !meta.is_file() {
            return Err(OptError::InvalidConfig(format!(
                "policy path '{}' is not a regular file",
                path.display()
            )));
        }
        if meta.len() > MAX_POLICY_FILE_BYTES {
            return Err(OptError::InvalidConfig(format!(
                "policy file '{}' exceeds {MAX_POLICY_FILE_BYTES} byte limit",
                path.display()
            )));
        }

        let mut bytes = Vec::with_capacity(meta.len().min(MAX_POLICY_FILE_BYTES) as usize);
        file.take(MAX_POLICY_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                OptError::InvalidConfig(format!("failed to read policy '{}': {e}", path.display()))
            })?;
        if bytes.len() as u64 > MAX_POLICY_FILE_BYTES {
            return Err(OptError::InvalidConfig(format!(
                "policy file '{}' grew past {MAX_POLICY_FILE_BYTES} byte limit",
                path.display()
            )));
        }

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("policy")
            .to_string();

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "onnx" {
            parse_onnx_mlp(&bytes, file_name)
        } else {
            parse_json_mlp(&bytes, file_name)
        }
    }

    /// Preference for each action, before the softmax.
    pub fn forward_logits(&self, obs: &[f32]) -> Result<Vec<f32>, OptError> {
        if self.layers.is_empty() {
            return Err(OptError::InvalidConfig("policy has no layers".into()));
        }
        if obs.len() != self.layers[0].in_dim {
            return Err(OptError::InvalidConfig(format!(
                "observation length {} != policy input dim {}",
                obs.len(),
                self.layers[0].in_dim
            )));
        }
        if obs.iter().any(|v| !v.is_finite()) {
            return Err(OptError::InvalidConfig(
                "observation contains non-finite values".into(),
            ));
        }
        let mut x = obs.to_vec();
        for layer in &self.layers {
            x = layer.forward(&x)?;
        }
        Ok(x)
    }

    /// Chooses one of the possible actions: the preferred one at temperature zero, else a random
    /// one from the softmax.
    pub fn select_action(
        &self,
        obs: &[f32],
        action_mask: &[bool],
        temperature: f32,
        rng: &mut SplitMix64,
    ) -> Result<usize, OptError> {
        let logits = self.forward_logits(obs)?;
        if action_mask.len() != logits.len() {
            return Err(OptError::InvalidConfig(format!(
                "action_mask length {} != policy output dim {}",
                action_mask.len(),
                logits.len()
            )));
        }

        let n = logits.len();
        let mut best_a: Option<usize> = None;
        let mut best_v = f32::NEG_INFINITY;

        for a in 0..n {
            if action_mask[a] && logits[a] > best_v {
                best_v = logits[a];
                best_a = Some(a);
            }
        }
        let best_a = best_a.ok_or_else(|| {
            OptError::InvalidConfig("no valid actions available in action_mask".into())
        })?;

        if !temperature.is_finite() || temperature <= 1e-4 {
            return Ok(best_a);
        }

        let inv_t = 1.0 / temperature.max(1e-3);
        let mut probs = vec![0.0f64; n];
        let mut sum = 0.0f64;
        for a in 0..n {
            if action_mask[a] {
                let w = (((logits[a] - best_v) * inv_t).clamp(-40.0, 0.0) as f64).exp();
                probs[a] = w;
                sum += w;
            }
        }
        if sum <= 1e-12 {
            return Ok(best_a);
        }
        let mut draw = (rng.next_f32() as f64) * sum;
        for a in 0..n {
            if probs[a] > 0.0 {
                draw -= probs[a];
                if draw <= 0.0 {
                    return Ok(a);
                }
            }
        }
        Ok(best_a)
    }

    /// Lets the policy design networks and returns the best and the most used valid one of each
    /// episode. The first episode always takes the preferred action, the others explore.
    pub(crate) fn design_networks(
        &self,
        env: &mut TransitDesignEnv<'_>,
        episodes: usize,
        seed: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<Genome>, OptError> {
        let mut rng = SplitMix64::new(seed);
        let mut designs = Vec::new();
        for episode in 0..episodes {
            let temperature = if episode == 0 {
                0.0
            } else {
                0.55 + 0.25 * episode as f32
            };
            let reset = env.reset();
            let (mut obs, mut mask) = (reset.obs, reset.action_mask);
            let mut best: Option<(f64, Genome)> = None;
            let mut most_used: Option<(f32, Genome)> = None;
            for _ in 0..env.max_steps() {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(OptError::Cancelled);
                }
                let action = self.select_action(&obs, &mask, temperature, &mut rng)?;
                let step = env.step(action);
                if step.is_feasible && step.within_budget {
                    let genome = env.current_genome();
                    if best.as_ref().is_none_or(|(score, _)| step.score > *score) {
                        best = Some((step.score, genome.clone()));
                    }
                    let share = step.metrics.transit_share_pct;
                    if most_used.as_ref().is_none_or(|(most, _)| share > *most) {
                        most_used = Some((share, genome.clone()));
                    }
                }
                (obs, mask) = (step.obs, step.action_mask);
                if step.terminated || step.truncated {
                    break;
                }
            }
            designs.extend(best.map(|(_, genome)| genome));
            designs.extend(most_used.map(|(_, genome)| genome));
        }
        Ok(designs)
    }
}

/// Reads and checks exported weights.
pub fn parse_json_mlp(bytes: &[u8], fallback_name: String) -> Result<MlpPolicy, OptError> {
    if bytes.len() as u64 > MAX_POLICY_FILE_BYTES {
        return Err(OptError::InvalidConfig(format!(
            "JSON policy exceeds {MAX_POLICY_FILE_BYTES} byte limit"
        )));
    }
    let mut policy: MlpPolicy = serde_json::from_slice(bytes)
        .map_err(|e| OptError::InvalidConfig(format!("invalid JSON policy: {e}")))?;
    if policy.name.trim().is_empty() {
        policy.name = fallback_name;
    }
    if policy.format.trim().is_empty() {
        policy.format = "json".into();
    }
    policy.validate()?;
    Ok(policy)
}
