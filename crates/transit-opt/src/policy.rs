use crate::config::OptError;
use crate::rl_env::{TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use crate::solver::UnlockedLineSpec;
use demand_gen::SplitMix64;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_POLICY_FILE_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB safety cap
const MAX_MLP_LAYERS: usize = 8;
const MAX_LAYER_WIDTH: usize = 2048;
const MAX_TOTAL_PARAMS: usize = 4_000_000;
const MAX_ONNX_NODES: usize = 64;
const MAX_ONNX_TENSORS: usize = 64;
const MAX_ONNX_ATTRS: usize = 32;
const ONNX_TENSOR_FLOAT: i32 = 1;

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

/// Summary metadata exposed to the Desktop UI & CLI for any loaded RL policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicySummary {
    pub name: String,
    pub format: String,
    pub obs_dim: usize,
    pub action_dim: usize,
    pub layer_dims: Vec<usize>,
    pub total_params: usize,
}

/// Pure-Rust Multi-Layer Perceptron RL Policy supporting BOTH `.onnx` (standard ONNX MLP graph)
/// and `.json` exported weights with zero external C++ runtime dependencies.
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

    /// Loads an RL policy from either a `.onnx` or `.json` file with bounded regular-file read
    /// and strict shape, graph-topology, and finiteness validation.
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

    /// Runs a validated forward pass producing finite action logits `[RL_ACTION_DIM]`.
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

    /// Selects a valid action respecting `action_mask`.
    /// - `temperature <= 1e-4`: deterministic masked argmax.
    /// - `temperature > 1e-4`: temperature-scaled masked softmax sample using `rng`.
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

    /// Executes deterministic + stochastic policy rollouts in `env` to generate distinct feasible
    /// neural seed genomes for hybrid RL + ALNS Pareto optimization.
    pub(crate) fn generate_seed_genomes(
        &self,
        env: &mut TransitDesignEnv<'_>,
        num_rollouts: usize,
        seed: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<Vec<UnlockedLineSpec>>, OptError> {
        self.validate()?;
        let mut rng = SplitMix64::new(seed ^ 0x524C_504F);
        let mut out: Vec<Vec<UnlockedLineSpec>> = Vec::with_capacity(num_rollouts * 2);
        let mut seen: BTreeSet<Vec<(usize, u8, bool, bool, u32)>> = BTreeSet::new();
        let max_steps = env.max_steps() as usize;

        // Preserve spec order & TSP flag because materialization order affects Metro crossing depth
        // and depot residual capacity assignment!
        let signature = |g: &[UnlockedLineSpec]| -> Vec<(usize, u8, bool, bool, u32)> {
            g.iter()
                .map(|l| {
                    (
                        l.corridor_idx,
                        l.mode as u8,
                        l.dedicated_lane,
                        l.tsp_enabled,
                        l.peak_headway_s,
                    )
                })
                .collect()
        };

        let is_cancelled = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);

        for r in 0..num_rollouts {
            if is_cancelled() {
                return Err(OptError::Cancelled);
            }
            let temp = if r == 0 {
                0.0
            } else {
                0.55 + 0.25 * (r as f32)
            };
            let reset = env.reset();
            let mut obs = reset.obs;
            let mut mask = reset.action_mask;
            let mut best_feasible: Option<(f64, Vec<UnlockedLineSpec>)> = None;
            let mut highest_ridership_feasible: Option<(f32, Vec<UnlockedLineSpec>)> = None;

            for _ in 0..max_steps {
                if is_cancelled() {
                    return Err(OptError::Cancelled);
                }
                let action = self.select_action(&obs, &mask, temp, &mut rng)?;
                let step = env.step(action);
                if step.is_feasible && step.within_budget {
                    let cur_g = env.current_genome();
                    if !cur_g.is_empty() {
                        if best_feasible
                            .as_ref()
                            .map(|(sc, _)| step.score > *sc)
                            .unwrap_or(true)
                        {
                            best_feasible = Some((step.score, cur_g.clone()));
                        }
                        let share = step.metrics.transit_share_pct;
                        if highest_ridership_feasible
                            .as_ref()
                            .map(|(sh, _)| share > *sh)
                            .unwrap_or(true)
                        {
                            highest_ridership_feasible = Some((share, cur_g));
                        }
                    }
                }
                obs = step.obs;
                mask = step.action_mask;
                if step.terminated || step.truncated {
                    break;
                }
            }

            for cand in [
                best_feasible.map(|(_, g)| g),
                highest_ridership_feasible.map(|(_, g)| g),
            ]
            .into_iter()
            .flatten()
            {
                let sig = signature(&cand);
                if seen.insert(sig) {
                    out.push(cand);
                }
            }
        }
        Ok(out)
    }
}

/// Parses a JSON-serialized MLP policy from bytes with bounded size & validation.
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

// ---------------------------------------------------------------------------
// Hardened Zero-Dependency Pure-Rust ONNX Protobuf MLP Parser
// Strictly validates wire format, tensor shapes/dtypes/storage, operator
// attributes (`transA`, `transB`, `alpha`, `beta`), and exact single-chain
// tensor dataflow from GraphProto `input` to `output`.
// ---------------------------------------------------------------------------

struct WireReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn eof(&self) -> bool {
        self.pos >= self.data.len()
    }
    fn read_varint(&mut self) -> Result<u64, OptError> {
        let mut val = 0u64;
        let mut shift = 0u32;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if shift == 63 {
                // 10th byte of a 64-bit varint may only carry bit 0 (value 0 or 1)
                if b > 1 {
                    return Err(OptError::InvalidConfig(
                        "ONNX varint 64-bit overflow".into(),
                    ));
                }
                val |= (b as u64) << 63;
                return Ok(val);
            }
            val |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(val);
            }
            shift += 7;
        }
        Err(OptError::InvalidConfig(
            "unexpected EOF in ONNX varint".into(),
        ))
    }
    fn read_bytes(&mut self) -> Result<&'a [u8], OptError> {
        let raw_len = self.read_varint()?;
        let len = usize::try_from(raw_len)
            .map_err(|_| OptError::InvalidConfig("ONNX length exceeds platform usize".into()))?;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| OptError::InvalidConfig("ONNX length overflow".into()))?;
        if end > self.data.len() {
            return Err(OptError::InvalidConfig("ONNX slice out of bounds".into()));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn read_string(&mut self) -> Result<String, OptError> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|_| OptError::InvalidConfig("ONNX string field is not valid UTF-8".into()))
    }
    fn read_f32(&mut self) -> Result<f32, OptError> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| OptError::InvalidConfig("ONNX f32 offset overflow".into()))?;
        if end > self.data.len() {
            return Err(OptError::InvalidConfig("unexpected EOF in ONNX f32".into()));
        }
        let arr: [u8; 4] = self.data[self.pos..end].try_into().unwrap();
        self.pos = end;
        Ok(f32::from_le_bytes(arr))
    }
    fn skip_field(&mut self, wire_type: u64) -> Result<(), OptError> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
            }
            1 => {
                let end = self
                    .pos
                    .checked_add(8)
                    .ok_or_else(|| OptError::InvalidConfig("ONNX 64-bit skip overflow".into()))?;
                if end > self.data.len() {
                    return Err(OptError::InvalidConfig("ONNX 64-bit skip EOF".into()));
                }
                self.pos = end;
            }
            2 => {
                let _ = self.read_bytes()?;
            }
            5 => {
                let _ = self.read_f32()?;
            }
            _ => {
                return Err(OptError::InvalidConfig(format!(
                    "unsupported ONNX protobuf wire type {wire_type}"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct OnnxTensor {
    name: String,
    dims: Vec<usize>,
    data_type: i32,
    data_location: i32,
    values: Vec<f32>,
}

impl OnnxTensor {
    fn validate_float(&self) -> Result<(), OptError> {
        if self.data_location != 0 {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' uses unsupported external data_location={}",
                self.name, self.data_location
            )));
        }
        if self.data_type != ONNX_TENSOR_FLOAT {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' has unsupported data_type {} (expected FLOAT=1)",
                self.name, self.data_type
            )));
        }
        if self.dims.is_empty() || self.dims.len() > 2 {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' must be 1D or 2D, got rank {}",
                self.name,
                self.dims.len()
            )));
        }
        let mut expected = 1usize;
        for &d in &self.dims {
            if d == 0 || d > MAX_LAYER_WIDTH {
                return Err(OptError::InvalidConfig(format!(
                    "ONNX tensor '{}' dimension {d} out of bounds 1..={MAX_LAYER_WIDTH}",
                    self.name
                )));
            }
            expected = expected.checked_mul(d).ok_or_else(|| {
                OptError::InvalidConfig(format!("ONNX tensor '{}' dimension overflow", self.name))
            })?;
        }
        if self.values.len() != expected {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' has {} values, expected {} for dims {:?}",
                self.name,
                self.values.len(),
                expected,
                self.dims
            )));
        }
        if self.values.iter().any(|v| !v.is_finite()) {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' contains non-finite values",
                self.name
            )));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct OnnxNode {
    inputs: Vec<String>,
    outputs: Vec<String>,
    op_type: String,
    domain: String,
    trans_a: i64,
    trans_b: i64,
    alpha: f32,
    beta: f32,
}

impl Default for OnnxNode {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            outputs: Vec::new(),
            op_type: String::new(),
            domain: String::new(),
            trans_a: 0,
            trans_b: 0,
            alpha: 1.0,
            beta: 1.0,
        }
    }
}

fn decode_dim(raw: u64) -> Result<usize, OptError> {
    let signed = raw as i64;
    if signed <= 0 {
        return Err(OptError::InvalidConfig(format!(
            "ONNX tensor dimension must be positive, got {signed}"
        )));
    }
    let dim = usize::try_from(signed)
        .map_err(|_| OptError::InvalidConfig("ONNX tensor dimension exceeds usize".into()))?;
    if dim > MAX_LAYER_WIDTH {
        return Err(OptError::InvalidConfig(format!(
            "ONNX tensor dimension {dim} exceeds MAX_LAYER_WIDTH ({MAX_LAYER_WIDTH})"
        )));
    }
    Ok(dim)
}

fn parse_tensor_proto(bytes: &[u8]) -> Result<OnnxTensor, OptError> {
    let mut r = WireReader::new(bytes);
    let mut t = OnnxTensor::default();
    let mut raw_data: Option<&[u8]> = None;
    let mut saw_float_data = false;

    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 0) => {
                if t.dims.len() >= 4 {
                    return Err(OptError::InvalidConfig("ONNX tensor rank exceeds 4".into()));
                }
                t.dims.push(decode_dim(r.read_varint()?)?);
            }
            (1, 2) => {
                let packed = r.read_bytes()?;
                let mut pr = WireReader::new(packed);
                while !pr.eof() {
                    if t.dims.len() >= 4 {
                        return Err(OptError::InvalidConfig("ONNX tensor rank exceeds 4".into()));
                    }
                    t.dims.push(decode_dim(pr.read_varint()?)?);
                }
            }
            (2, 0) => {
                let raw_dt = r.read_varint()?;
                t.data_type = i32::try_from(raw_dt as i64).map_err(|_| {
                    OptError::InvalidConfig("ONNX tensor data_type out of range".into())
                })?;
            }
            (4, 5) => {
                saw_float_data = true;
                if t.values.len() >= MAX_TOTAL_PARAMS {
                    return Err(OptError::InvalidConfig(
                        "ONNX tensor float_data too large".into(),
                    ));
                }
                t.values.push(r.read_f32()?);
            }
            (4, 2) => {
                saw_float_data = true;
                let packed = r.read_bytes()?;
                if packed.len() % 4 != 0 {
                    return Err(OptError::InvalidConfig(
                        "ONNX packed float_data misaligned".into(),
                    ));
                }
                let count = packed.len() / 4;
                if t.values.len().saturating_add(count) > MAX_TOTAL_PARAMS {
                    return Err(OptError::InvalidConfig(
                        "ONNX tensor float_data too large".into(),
                    ));
                }
                t.values.reserve(count);
                for ch in packed.chunks_exact(4) {
                    t.values.push(f32::from_le_bytes(ch.try_into().unwrap()));
                }
            }
            (8, 2) => {
                t.name = r.read_string()?;
            }
            (9, 2) => {
                raw_data = Some(r.read_bytes()?);
            }
            (14, 0) => {
                let raw_loc = r.read_varint()?;
                t.data_location = i32::try_from(raw_loc as i64).map_err(|_| {
                    OptError::InvalidConfig("ONNX tensor data_location out of range".into())
                })?;
            }
            _ => r.skip_field(wt)?,
        }
    }

    if let Some(raw) = raw_data {
        if saw_float_data {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' sets both float_data and raw_data",
                t.name
            )));
        }
        if t.data_type != ONNX_TENSOR_FLOAT {
            return Err(OptError::InvalidConfig(format!(
                "ONNX tensor '{}' has unsupported data_type {} (expected FLOAT=1)",
                t.name, t.data_type
            )));
        }
        if raw.len() % 4 != 0 {
            return Err(OptError::InvalidConfig("ONNX raw_data misaligned".into()));
        }
        let count = raw.len() / 4;
        if count > MAX_TOTAL_PARAMS {
            return Err(OptError::InvalidConfig(
                "ONNX tensor raw_data too large".into(),
            ));
        }
        t.values = raw
            .chunks_exact(4)
            .map(|ch| f32::from_le_bytes(ch.try_into().unwrap()))
            .collect();
    }
    Ok(t)
}

#[derive(Debug)]
struct OnnxAttr {
    name: String,
    f_val: Option<f32>,
    i_val: Option<i64>,
    attr_type: Option<i64>,
}

fn parse_attr_proto(bytes: &[u8]) -> Result<OnnxAttr, OptError> {
    let mut r = WireReader::new(bytes);
    let mut name = String::new();
    let mut f_val = None;
    let mut i_val = None;
    let mut attr_type = None;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => name = r.read_string()?,
            (2, 5) => f_val = Some(r.read_f32()?),
            (3, 0) => i_val = Some(r.read_varint()? as i64),
            (20, 0) => attr_type = Some(r.read_varint()? as i64),
            _ => r.skip_field(wt)?,
        }
    }
    Ok(OnnxAttr {
        name,
        f_val,
        i_val,
        attr_type,
    })
}

fn parse_node_proto(bytes: &[u8]) -> Result<OnnxNode, OptError> {
    let mut r = WireReader::new(bytes);
    let mut node = OnnxNode::default();
    let mut attr_count = 0usize;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => {
                if node.inputs.len() >= 8 {
                    return Err(OptError::InvalidConfig(
                        "ONNX node has too many inputs".into(),
                    ));
                }
                node.inputs.push(r.read_string()?);
            }
            (2, 2) => {
                if node.outputs.len() >= 4 {
                    return Err(OptError::InvalidConfig(
                        "ONNX node has too many outputs".into(),
                    ));
                }
                node.outputs.push(r.read_string()?);
            }
            (4, 2) => node.op_type = r.read_string()?,
            (5, 2) => {
                attr_count += 1;
                if attr_count > MAX_ONNX_ATTRS {
                    return Err(OptError::InvalidConfig(
                        "ONNX node has too many attributes".into(),
                    ));
                }
                let attr = parse_attr_proto(r.read_bytes()?)?;
                match attr.name.as_str() {
                    "transA" => {
                        node.trans_a = attr.i_val.unwrap_or(0);
                    }
                    "transB" => {
                        node.trans_b = attr.i_val.unwrap_or(0);
                    }
                    "alpha" => {
                        node.alpha = attr.f_val.unwrap_or(1.0);
                    }
                    "beta" => {
                        node.beta = attr.f_val.unwrap_or(1.0);
                    }
                    other => {
                        // Reject unknown non-metadata attributes that could alter op semantics
                        let _ = attr.attr_type;
                        return Err(OptError::InvalidConfig(format!(
                            "unsupported ONNX attribute '{other}' on node '{}'",
                            node.op_type
                        )));
                    }
                }
            }
            (7, 2) => node.domain = r.read_string()?,
            _ => r.skip_field(wt)?,
        }
    }
    Ok(node)
}

fn parse_value_info_name(bytes: &[u8]) -> Result<String, OptError> {
    let mut r = WireReader::new(bytes);
    let mut name = String::new();
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => name = r.read_string()?,
            _ => r.skip_field(wt)?,
        }
    }
    Ok(name)
}

/// Parses an ONNX `ModelProto` containing a strict sequential MLP (`Gemm` / `MatMul`+`Add`, `Relu`, `Tanh`).
/// Follows exact tensor dataflow from the declared graph input to the declared graph output.
pub fn parse_onnx_mlp(bytes: &[u8], name: String) -> Result<MlpPolicy, OptError> {
    if bytes.len() as u64 > MAX_POLICY_FILE_BYTES {
        return Err(OptError::InvalidConfig(format!(
            "ONNX payload exceeds {MAX_POLICY_FILE_BYTES} byte limit"
        )));
    }
    let mut r = WireReader::new(bytes);
    let mut graph_bytes: Option<&[u8]> = None;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        if field == 7 && wt == 2 {
            if graph_bytes.is_some() {
                return Err(OptError::InvalidConfig(
                    "ONNX ModelProto contains duplicate GraphProto fields".into(),
                ));
            }
            graph_bytes = Some(r.read_bytes()?);
        } else {
            r.skip_field(wt)?;
        }
    }
    let gb = graph_bytes
        .ok_or_else(|| OptError::InvalidConfig("ONNX file missing GraphProto".into()))?;

    let mut gr = WireReader::new(gb);
    let mut nodes: Vec<OnnxNode> = Vec::new();
    let mut tensors: BTreeMap<String, OnnxTensor> = BTreeMap::new();
    let mut graph_inputs: Vec<String> = Vec::new();
    let mut graph_outputs: Vec<String> = Vec::new();
    let mut total_init_params = 0usize;

    while !gr.eof() {
        let tag = gr.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => {
                if nodes.len() >= MAX_ONNX_NODES {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX graph exceeds {MAX_ONNX_NODES} node limit"
                    )));
                }
                nodes.push(parse_node_proto(gr.read_bytes()?)?);
            }
            (5, 2) => {
                if tensors.len() >= MAX_ONNX_TENSORS {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX graph exceeds {MAX_ONNX_TENSORS} initializer limit"
                    )));
                }
                let t = parse_tensor_proto(gr.read_bytes()?)?;
                if t.name.is_empty() {
                    return Err(OptError::InvalidConfig(
                        "ONNX initializer tensor has empty name".into(),
                    ));
                }
                total_init_params =
                    total_init_params
                        .checked_add(t.values.len())
                        .ok_or_else(|| {
                            OptError::InvalidConfig("ONNX parameter count overflow".into())
                        })?;
                if total_init_params > MAX_TOTAL_PARAMS {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX initializer parameters exceed {MAX_TOTAL_PARAMS} limit"
                    )));
                }
                if tensors.insert(t.name.clone(), t).is_some() {
                    return Err(OptError::InvalidConfig(
                        "ONNX graph contains duplicate initializer name".into(),
                    ));
                }
            }
            (11, 2) => {
                let in_name = parse_value_info_name(gr.read_bytes()?)?;
                if !in_name.is_empty() {
                    graph_inputs.push(in_name);
                }
            }
            (12, 2) => {
                let out_name = parse_value_info_name(gr.read_bytes()?)?;
                if !out_name.is_empty() {
                    graph_outputs.push(out_name);
                }
            }
            _ => gr.skip_field(wt)?,
        }
    }

    if nodes.is_empty() {
        return Err(OptError::InvalidConfig("ONNX graph has no nodes".into()));
    }

    // Identify the single dynamic graph input (excluding any initializers listed in graph.input)
    let dynamic_inputs: Vec<String> = graph_inputs
        .into_iter()
        .filter(|n| !tensors.contains_key(n))
        .collect();
    if dynamic_inputs.len() != 1 {
        return Err(OptError::InvalidConfig(format!(
            "ONNX MLP must declare exactly 1 dynamic graph input, found {}",
            dynamic_inputs.len()
        )));
    }
    if graph_outputs.len() != 1 {
        return Err(OptError::InvalidConfig(format!(
            "ONNX MLP must declare exactly 1 graph output, found {}",
            graph_outputs.len()
        )));
    }
    let graph_input = dynamic_inputs[0].clone();
    let graph_output = graph_outputs[0].clone();

    // Validate node domains & outputs up front
    let mut output_names: BTreeSet<&str> = BTreeSet::new();
    for node in &nodes {
        if !node.domain.is_empty() && node.domain != "ai.onnx" {
            return Err(OptError::InvalidConfig(format!(
                "unsupported ONNX operator domain '{}' on '{}'",
                node.domain, node.op_type
            )));
        }
        if node.outputs.len() != 1 || node.outputs[0].is_empty() {
            return Err(OptError::InvalidConfig(format!(
                "ONNX node '{}' must have exactly 1 non-empty output",
                node.op_type
            )));
        }
        if !output_names.insert(node.outputs[0].as_str()) {
            return Err(OptError::InvalidConfig(format!(
                "ONNX graph defines duplicate output tensor '{}'",
                node.outputs[0]
            )));
        }
    }

    // Follow exact single-chain dataflow from `graph_input` to `graph_output`
    let mut current_tensor = graph_input;
    let mut visited = vec![false; nodes.len()];
    let mut visited_count = 0usize;

    struct LayerState {
        layer: DenseLayer,
        has_bias: bool,
        has_activation: bool,
    }
    let mut states: Vec<LayerState> = Vec::new();

    while visited_count < nodes.len() {
        // Find all unvisited nodes that consume `current_tensor`
        let consumers: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(idx, n)| !visited[*idx] && n.inputs.iter().any(|inp| inp == &current_tensor))
            .map(|(idx, _)| idx)
            .collect();

        if consumers.is_empty() {
            break;
        }
        if consumers.len() > 1 {
            return Err(OptError::InvalidConfig(format!(
                "ONNX graph branches from tensor '{}' ({} consumers); only sequential MLPs are supported",
                current_tensor,
                consumers.len()
            )));
        }

        let ni = consumers[0];
        visited[ni] = true;
        visited_count += 1;
        let node = &nodes[ni];

        match node.op_type.as_str() {
            "Gemm" => {
                if node.inputs.len() < 2 || node.inputs.len() > 3 {
                    return Err(OptError::InvalidConfig(
                        "ONNX Gemm must have 2 or 3 inputs".into(),
                    ));
                }
                if node.inputs[0] != current_tensor {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX Gemm input[0] '{}' does not match active tensor '{current_tensor}'",
                        node.inputs[0]
                    )));
                }
                if node.trans_a != 0 {
                    return Err(OptError::InvalidConfig(
                        "ONNX Gemm with transA != 0 is unsupported".into(),
                    ));
                }
                if !node.alpha.is_finite() || !node.beta.is_finite() {
                    return Err(OptError::InvalidConfig(
                        "ONNX Gemm has non-finite alpha/beta attribute".into(),
                    ));
                }

                let w_t = tensors.get(&node.inputs[1]).ok_or_else(|| {
                    OptError::InvalidConfig(format!(
                        "ONNX missing Gemm weight '{}'",
                        node.inputs[1]
                    ))
                })?;
                w_t.validate_float()?;
                if w_t.dims.len() != 2 {
                    return Err(OptError::InvalidConfig(
                        "ONNX Gemm weight must be 2D".into(),
                    ));
                }

                let (in_dim, out_dim, mut weights) = if node.trans_b != 0 {
                    // Stored as [out_dim, in_dim] -> already row-major for DenseLayer
                    (w_t.dims[1], w_t.dims[0], w_t.values.clone())
                } else {
                    // Stored as [in_dim, out_dim] -> validated transpose to [out_dim, in_dim]
                    let id = w_t.dims[0];
                    let od = w_t.dims[1];
                    let mut tr = vec![0.0f32; id * od];
                    for i in 0..id {
                        for o in 0..od {
                            tr[o * id + i] = w_t.values[i * od + o];
                        }
                    }
                    (id, od, tr)
                };
                if (node.alpha - 1.0).abs() > 1e-7 {
                    for w in &mut weights {
                        *w *= node.alpha;
                    }
                }

                let (bias, has_bias) = if let Some(b_name) = node.inputs.get(2) {
                    if b_name.is_empty() {
                        (vec![0.0; out_dim], false)
                    } else {
                        let b_t = tensors.get(b_name).ok_or_else(|| {
                            OptError::InvalidConfig(format!(
                                "ONNX Gemm bias '{b_name}' is not a constant initializer"
                            ))
                        })?;
                        b_t.validate_float()?;
                        if b_t.dims.len() != 1 || b_t.dims[0] != out_dim {
                            return Err(OptError::InvalidConfig(format!(
                                "ONNX Gemm bias '{b_name}' must be 1D [{out_dim}], got {:?}",
                                b_t.dims
                            )));
                        }
                        let b_vec: Vec<f32> = if node.beta == 0.0 {
                            vec![0.0; out_dim]
                        } else if (node.beta - 1.0).abs() <= 1e-7 {
                            b_t.values.clone()
                        } else {
                            b_t.values.iter().map(|&v| v * node.beta).collect()
                        };
                        (b_vec, true)
                    }
                } else {
                    (vec![0.0; out_dim], false)
                };

                states.push(LayerState {
                    layer: DenseLayer {
                        in_dim,
                        out_dim,
                        weights,
                        bias,
                        activation: Activation::Linear,
                    },
                    has_bias,
                    has_activation: false,
                });
            }
            "MatMul" => {
                if node.inputs.len() != 2 {
                    return Err(OptError::InvalidConfig(
                        "ONNX MatMul must have 2 inputs".into(),
                    ));
                }
                if node.inputs[0] != current_tensor {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX MatMul input[0] '{}' does not match active tensor '{current_tensor}'",
                        node.inputs[0]
                    )));
                }
                let w_t = tensors.get(&node.inputs[1]).ok_or_else(|| {
                    OptError::InvalidConfig(format!(
                        "ONNX missing MatMul weight '{}'",
                        node.inputs[1]
                    ))
                })?;
                w_t.validate_float()?;
                if w_t.dims.len() != 2 {
                    return Err(OptError::InvalidConfig(
                        "ONNX MatMul weight must be 2D".into(),
                    ));
                }
                let id = w_t.dims[0];
                let od = w_t.dims[1];
                let mut tr = vec![0.0f32; id * od];
                for i in 0..id {
                    for o in 0..od {
                        tr[o * id + i] = w_t.values[i * od + o];
                    }
                }
                states.push(LayerState {
                    layer: DenseLayer {
                        in_dim: id,
                        out_dim: od,
                        weights: tr,
                        bias: vec![0.0; od],
                        activation: Activation::Linear,
                    },
                    has_bias: false,
                    has_activation: false,
                });
            }
            "Add" => {
                if node.inputs.len() != 2 {
                    return Err(OptError::InvalidConfig(
                        "ONNX Add must have 2 inputs".into(),
                    ));
                }
                let last = states.last_mut().ok_or_else(|| {
                    OptError::InvalidConfig("ONNX Add must follow a MatMul or biasless Gemm".into())
                })?;
                if last.has_activation {
                    return Err(OptError::InvalidConfig(
                        "ONNX Add after activation cannot be folded into preceding linear layer"
                            .into(),
                    ));
                }
                if last.has_bias {
                    return Err(OptError::InvalidConfig(
                        "ONNX Add on a layer that already has a bias is unsupported".into(),
                    ));
                }
                let bias_name = if node.inputs[0] == current_tensor {
                    &node.inputs[1]
                } else if node.inputs[1] == current_tensor {
                    &node.inputs[0]
                } else {
                    return Err(OptError::InvalidConfig(
                        "ONNX Add does not reference active tensor".into(),
                    ));
                };
                let bt = tensors.get(bias_name).ok_or_else(|| {
                    OptError::InvalidConfig(format!(
                        "ONNX Add input '{bias_name}' is not a constant bias initializer (residual adds are unsupported)"
                    ))
                })?;
                bt.validate_float()?;
                if bt.dims.len() != 1 || bt.dims[0] != last.layer.out_dim {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX Add bias '{bias_name}' must be 1D [{}], got {:?}",
                        last.layer.out_dim, bt.dims
                    )));
                }
                last.layer.bias = bt.values.clone();
                last.has_bias = true;
            }
            "Relu" | "Tanh" => {
                if node.inputs.len() != 1 || node.inputs[0] != current_tensor {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX {} must take active tensor '{current_tensor}' as its single input",
                        node.op_type
                    )));
                }
                let last = states.last_mut().ok_or_else(|| {
                    OptError::InvalidConfig(format!(
                        "ONNX {} cannot precede the first linear layer",
                        node.op_type
                    ))
                })?;
                if last.has_activation {
                    return Err(OptError::InvalidConfig(format!(
                        "ONNX {} chained directly after another activation is unsupported",
                        node.op_type
                    )));
                }
                last.layer.activation = if node.op_type == "Relu" {
                    Activation::Relu
                } else {
                    Activation::Tanh
                };
                last.has_activation = true;
            }
            other => {
                return Err(OptError::InvalidConfig(format!(
                    "unsupported ONNX op '{other}' (expected MLP: Gemm/MatMul, Add, Relu, Tanh)"
                )));
            }
        }

        current_tensor = node.outputs[0].clone();
    }

    if visited_count != nodes.len() {
        return Err(OptError::InvalidConfig(format!(
            "ONNX graph has {} disconnected/unused node(s); only single-chain MLPs are supported",
            nodes.len() - visited_count
        )));
    }
    if current_tensor != graph_output {
        return Err(OptError::InvalidConfig(format!(
            "ONNX graph chain ended at tensor '{current_tensor}', expected declared output '{graph_output}'"
        )));
    }

    let policy = MlpPolicy {
        name,
        format: "onnx".into(),
        layers: states.into_iter().map(|s| s.layer).collect(),
    };
    policy.validate()?;
    Ok(policy)
}
