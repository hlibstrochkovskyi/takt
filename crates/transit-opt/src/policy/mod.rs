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

fn invalid(message: impl Into<String>) -> OptError {
    OptError::InvalidConfig(message.into())
}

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
    fn validate(&self) -> Result<(), OptError> {
        let size = format!("{}x{}", self.in_dim, self.out_dim);
        let widths = 1..=MAX_LAYER_WIDTH;
        if !widths.contains(&self.in_dim) || !widths.contains(&self.out_dim) {
            return Err(invalid(format!(
                "policy layer of size {size} is too large or empty"
            )));
        }
        if self.weights.len() != self.in_dim * self.out_dim || self.bias.len() != self.out_dim {
            return Err(invalid(format!(
                "policy layer of size {size} has the wrong number of weights"
            )));
        }
        if self
            .weights
            .iter()
            .chain(&self.bias)
            .any(|w| !w.is_finite())
        {
            return Err(invalid("policy contains infinite or undefined weights"));
        }
        Ok(())
    }

    fn forward(&self, input: &[f32]) -> Vec<f32> {
        let rows = self.weights.chunks_exact(self.in_dim).zip(&self.bias);
        rows.map(|(row, &bias)| {
            let sum = row.iter().zip(input).fold(bias, |sum, (w, x)| sum + w * x);
            match self.activation {
                Activation::Linear => sum,
                Activation::Relu => sum.max(0.0),
                Activation::Tanh => sum.tanh(),
            }
        })
        .collect()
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
        let count = self.layers.len();
        if !(1..=MAX_MLP_LAYERS).contains(&count) {
            return Err(invalid(format!(
                "policy has {count} layers, expected 1 to {MAX_MLP_LAYERS}"
            )));
        }
        let mut width = RL_OBS_DIM;
        for (i, layer) in self.layers.iter().enumerate() {
            layer.validate()?;
            if layer.in_dim != width {
                return Err(invalid(format!(
                    "policy layer {i} has {} inputs, expected {width}",
                    layer.in_dim
                )));
            }
            width = layer.out_dim;
        }
        if width != RL_ACTION_DIM {
            return Err(invalid(format!(
                "policy has {width} outputs, expected {RL_ACTION_DIM}"
            )));
        }
        Ok(())
    }

    pub fn summary(&self) -> PolicySummary {
        let input = self.layers.first().map_or(0, |l| l.in_dim);
        let widths = std::iter::once(input).chain(self.layers.iter().map(|l| l.out_dim));
        PolicySummary {
            name: self.name.clone(),
            format: self.format.clone(),
            obs_dim: input,
            action_dim: self.layers.last().map_or(0, |l| l.out_dim),
            layer_dims: widths.collect(),
            total_params: self
                .layers
                .iter()
                .map(|l| l.weights.len() + l.bias.len())
                .sum(),
        }
    }

    /// Loads a policy from an `.onnx` or `.json` file.
    pub fn load_from_path(path: &Path) -> Result<Self, OptError> {
        let failed = |e: std::io::Error| invalid(format!("cannot read '{}': {e}", path.display()));
        let file = File::open(path).map_err(failed)?;
        if !file.metadata().map_err(failed)?.is_file() {
            return Err(invalid(format!("'{}' is not a file", path.display())));
        }
        // One byte more than permitted, so that the parsers notice files that are too large.
        let mut bytes = Vec::new();
        file.take(MAX_POLICY_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(failed)?;

        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let is_onnx = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("onnx"));
        if is_onnx {
            parse_onnx_mlp(&bytes, name)
        } else {
            parse_json_mlp(&bytes, name)
        }
    }

    /// Preference for each action, before the softmax.
    pub fn forward_logits(&self, obs: &[f32]) -> Result<Vec<f32>, OptError> {
        let expected = self.layers.first().map_or(0, |l| l.in_dim);
        if obs.len() != expected {
            return Err(invalid(format!(
                "policy got {} inputs, expected {expected}",
                obs.len()
            )));
        }
        let logits = self
            .layers
            .iter()
            .fold(obs.to_vec(), |x, layer| layer.forward(&x));
        if logits.iter().any(|v| !v.is_finite()) {
            return Err(invalid(
                "policy computed an infinite or undefined preference",
            ));
        }
        Ok(logits)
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
            let (mask, actions) = (action_mask.len(), logits.len());
            return Err(invalid(format!(
                "action mask has {mask} entries, expected {actions}"
            )));
        }
        let possible = || (0..logits.len()).filter(|&a| action_mask[a]);
        // The first one of equal actions.
        let preferred = possible()
            .rev()
            .max_by(|&a, &b| logits[a].total_cmp(&logits[b]))
            .ok_or_else(|| invalid("no action is possible"))?;
        if !temperature.is_finite() || temperature <= 1e-4 {
            return Ok(preferred);
        }

        let weight = |a: usize| {
            let exponent = (logits[a] - logits[preferred]) / temperature.max(1e-3);
            f64::from(exponent.max(-40.0)).exp()
        };
        let mut draw = f64::from(rng.next_f32()) * possible().map(weight).sum::<f64>();
        let drawn = possible().find(|&a| {
            draw -= weight(a);
            draw <= 0.0
        });
        Ok(drawn.unwrap_or(preferred))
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
        return Err(invalid(format!(
            "policy file exceeds {MAX_POLICY_FILE_BYTES} bytes"
        )));
    }
    let mut policy: MlpPolicy = serde_json::from_slice(bytes)
        .map_err(|e| invalid(format!("policy file is not valid: {e}")))?;
    if policy.name.trim().is_empty() {
        policy.name = fallback_name;
    }
    if policy.format.trim().is_empty() {
        policy.format = "json".into();
    }
    policy.validate()?;
    Ok(policy)
}
