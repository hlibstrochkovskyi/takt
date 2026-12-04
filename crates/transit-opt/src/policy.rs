use crate::config::OptError;
use crate::rl_env::{TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM};
use crate::solver::UnlockedLineSpec;
use demand_gen::SplitMix64;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const MAX_POLICY_FILE_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB safety cap
const MAX_MLP_LAYERS: usize = 8;
const MAX_LAYER_WIDTH: usize = 2048;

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
        let expected_w = self.in_dim.saturating_mul(self.out_dim);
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

    pub fn forward(&self, input: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0f32; self.out_dim];
        for o in 0..self.out_dim {
            let row = &self.weights[o * self.in_dim..(o + 1) * self.in_dim];
            let mut acc = self.bias[o];
            for i in 0..self.in_dim {
                acc += row[i] * input[i];
            }
            out[o] = match self.activation {
                Activation::Linear => acc,
                Activation::Relu => acc.max(0.0),
                Activation::Tanh => acc.tanh(),
            };
        }
        out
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
    pub name: String,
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
        for (idx, layer) in self.layers.iter().enumerate() {
            layer.validate()?;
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

    /// Loads an RL policy from either a `.onnx` or `.json` file with strict size & shape validation.
    pub fn load_from_path(path: &Path) -> Result<Self, OptError> {
        let meta = fs::metadata(path).map_err(|e| {
            OptError::InvalidConfig(format!("failed to stat policy '{}': {e}", path.display()))
        })?;
        if meta.len() > MAX_POLICY_FILE_BYTES {
            return Err(OptError::InvalidConfig(format!(
                "policy file '{}' exceeds {MAX_POLICY_FILE_BYTES} byte limit",
                path.display()
            )));
        }
        let bytes = fs::read(path).map_err(|e| {
            OptError::InvalidConfig(format!("failed to read policy '{}': {e}", path.display()))
        })?;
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

        let policy = if ext == "onnx" {
            parse_onnx_mlp(&bytes, file_name)?
        } else {
            let mut p: MlpPolicy = serde_json::from_slice(&bytes).map_err(|e| {
                OptError::InvalidConfig(format!("invalid JSON policy '{}': {e}", path.display()))
            })?;
            if p.name.is_empty() {
                p.name = file_name;
            }
            if p.format.is_empty() {
                p.format = "json".into();
            }
            p
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Runs a forward pass producing raw action logits `[RL_ACTION_DIM]`.
    pub fn forward_logits(&self, obs: &[f32]) -> Vec<f32> {
        let mut x = obs.to_vec();
        for layer in &self.layers {
            x = layer.forward(&x);
        }
        x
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
    ) -> usize {
        let logits = self.forward_logits(obs);
        let n = logits.len().min(action_mask.len());
        let mut best_a = 0usize;
        let mut best_v = f32::NEG_INFINITY;

        for a in 0..n {
            if action_mask[a] && logits[a].is_finite() && logits[a] > best_v {
                best_v = logits[a];
                best_a = a;
            }
        }
        if !best_v.is_finite() || temperature <= 1e-4 {
            return best_a;
        }

        let inv_t = 1.0 / temperature.max(1e-3);
        let mut probs = vec![0.0f64; n];
        let mut sum = 0.0f64;
        for a in 0..n {
            if action_mask[a] && logits[a].is_finite() {
                let w = (((logits[a] - best_v) * inv_t).clamp(-40.0, 0.0) as f64).exp();
                probs[a] = w;
                sum += w;
            }
        }
        if sum <= 1e-12 {
            return best_a;
        }
        let mut draw = (rng.next_f32() as f64) * sum;
        for a in 0..n {
            if probs[a] > 0.0 {
                draw -= probs[a];
                if draw <= 0.0 {
                    return a;
                }
            }
        }
        best_a
    }

    /// Executes deterministic + stochastic policy rollouts in `env` to generate strong neural
    /// seed genomes for hybrid RL + ALNS Pareto optimization!
    pub(crate) fn generate_seed_genomes(
        &self,
        env: &mut TransitDesignEnv,
        num_rollouts: usize,
        seed: u64,
    ) -> Vec<Vec<UnlockedLineSpec>> {
        let mut rng = SplitMix64::new(seed ^ 0x524C_504F);
        let mut out = Vec::with_capacity(num_rollouts);

        for r in 0..num_rollouts {
            let temp = if r == 0 { 0.0 } else { 0.55 + 0.25 * (r as f32) };
            let reset = env.reset();
            let mut obs = reset.obs;
            let mut mask = reset.action_mask;
            let mut best_genome = Vec::new();
            let mut best_score = reset.baseline_score;

            for _ in 0..12 {
                let action = self.select_action(&obs, &mask, temp, &mut rng);
                let step = env.step(action);
                if step.score > best_score && step.is_feasible && step.within_budget {
                    best_score = step.score;
                    best_genome = env.current_genome();
                }
                obs = step.obs;
                mask = step.action_mask;
                if step.terminated || step.truncated {
                    break;
                }
            }
            if !best_genome.is_empty() {
                out.push(best_genome);
            } else {
                let cur = env.current_genome();
                if !cur.is_empty() {
                    out.push(cur);
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Compact Zero-Dependency Pure-Rust ONNX Protobuf MLP Parser
// Supports standard `ModelProto -> GraphProto -> Gemm/MatMul+Add+Relu/Tanh`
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
            if shift >= 64 {
                return Err(OptError::InvalidConfig("ONNX varint overflow".into()));
            }
            val |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(val);
            }
            shift += 7;
        }
        Err(OptError::InvalidConfig("unexpected EOF in ONNX varint".into()))
    }
    fn read_bytes(&mut self) -> Result<&'a [u8], OptError> {
        let len = self.read_varint()? as usize;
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
    fn read_f32(&mut self) -> Result<f32, OptError> {
        if self.pos + 4 > self.data.len() {
            return Err(OptError::InvalidConfig("unexpected EOF in ONNX f32".into()));
        }
        let arr: [u8; 4] = self.data[self.pos..self.pos + 4].try_into().unwrap();
        self.pos += 4;
        Ok(f32::from_le_bytes(arr))
    }
    fn skip_field(&mut self, wire_type: u64) -> Result<(), OptError> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
            }
            1 => {
                if self.pos + 8 > self.data.len() {
                    return Err(OptError::InvalidConfig("ONNX 64-bit skip EOF".into()));
                }
                self.pos += 8;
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
    values: Vec<f32>,
}

#[derive(Debug, Default)]
struct OnnxNode {
    inputs: Vec<String>,
    op_type: String,
    trans_b: i64,
}

fn parse_tensor_proto(bytes: &[u8]) -> Result<OnnxTensor, OptError> {
    let mut r = WireReader::new(bytes);
    let mut t = OnnxTensor::default();
    let mut raw_data: Option<&[u8]> = None;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 0) => t.dims.push(r.read_varint()? as usize),
            (1, 2) => {
                let packed = r.read_bytes()?;
                let mut pr = WireReader::new(packed);
                while !pr.eof() {
                    t.dims.push(pr.read_varint()? as usize);
                }
            }
            (2, 0) => t.data_type = r.read_varint()? as i32,
            (4, 5) => t.values.push(r.read_f32()?),
            (4, 2) => {
                let packed = r.read_bytes()?;
                if packed.len() % 4 != 0 {
                    return Err(OptError::InvalidConfig("ONNX packed float_data misaligned".into()));
                }
                for ch in packed.chunks_exact(4) {
                    t.values.push(f32::from_le_bytes(ch.try_into().unwrap()));
                }
            }
            (8, 2) => {
                let b = r.read_bytes()?;
                t.name = String::from_utf8_lossy(b).into_owned();
            }
            (9, 2) => {
                raw_data = Some(r.read_bytes()?);
            }
            _ => r.skip_field(wt)?,
        }
    }
    if t.values.is_empty() {
        if let Some(raw) = raw_data {
            if t.data_type != 1 {
                return Err(OptError::InvalidConfig(format!(
                    "ONNX tensor '{}' has unsupported data_type {} (expected FLOAT=1)",
                    t.name, t.data_type
                )));
            }
            if raw.len() % 4 != 0 {
                return Err(OptError::InvalidConfig("ONNX raw_data misaligned".into()));
            }
            t.values = raw
                .chunks_exact(4)
                .map(|ch| f32::from_le_bytes(ch.try_into().unwrap()))
                .collect();
        }
    }
    Ok(t)
}

fn parse_attr_int(bytes: &[u8]) -> Result<(String, i64), OptError> {
    let mut r = WireReader::new(bytes);
    let mut name = String::new();
    let mut i_val = 0i64;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => name = String::from_utf8_lossy(r.read_bytes()?).into_owned(),
            (3, 0) => i_val = r.read_varint()? as i64,
            _ => r.skip_field(wt)?,
        }
    }
    Ok((name, i_val))
}

fn parse_node_proto(bytes: &[u8]) -> Result<OnnxNode, OptError> {
    let mut r = WireReader::new(bytes);
    let mut node = OnnxNode::default();
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => node
                .inputs
                .push(String::from_utf8_lossy(r.read_bytes()?).into_owned()),
            (4, 2) => node.op_type = String::from_utf8_lossy(r.read_bytes()?).into_owned(),
            (5, 2) => {
                let (aname, aval) = parse_attr_int(r.read_bytes()?)?;
                if aname == "transB" {
                    node.trans_b = aval;
                }
            }
            _ => r.skip_field(wt)?,
        }
    }
    Ok(node)
}

/// Parses an ONNX `ModelProto` containing a sequential MLP (`Gemm` / `MatMul`+`Add`, `Relu`, `Tanh`).
pub fn parse_onnx_mlp(bytes: &[u8], name: String) -> Result<MlpPolicy, OptError> {
    let mut r = WireReader::new(bytes);
    let mut graph_bytes: Option<&[u8]> = None;
    while !r.eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        if field == 7 && wt == 2 {
            graph_bytes = Some(r.read_bytes()?);
        } else {
            r.skip_field(wt)?;
        }
    }
    let gb = graph_bytes.ok_or_else(|| OptError::InvalidConfig("ONNX file missing GraphProto".into()))?;

    let mut gr = WireReader::new(gb);
    let mut nodes: Vec<OnnxNode> = Vec::new();
    let mut tensors: BTreeMap<String, OnnxTensor> = BTreeMap::new();
    while !gr.eof() {
        let tag = gr.read_varint()?;
        let field = tag >> 3;
        let wt = tag & 7;
        match (field, wt) {
            (1, 2) => nodes.push(parse_node_proto(gr.read_bytes()?)?),
            (5, 2) => {
                let t = parse_tensor_proto(gr.read_bytes()?)?;
                if !t.name.is_empty() {
                    tensors.insert(t.name.clone(), t);
                }
            }
            _ => gr.skip_field(wt)?,
        }
    }

    let mut layers: Vec<DenseLayer> = Vec::new();
    for node in &nodes {
        match node.op_type.as_str() {
            "Gemm" => {
                if node.inputs.len() < 2 {
                    return Err(OptError::InvalidConfig("ONNX Gemm missing weight input".into()));
                }
                let w_t = tensors.get(&node.inputs[1]).ok_or_else(|| {
                    OptError::InvalidConfig(format!("ONNX missing weight tensor '{}'", node.inputs[1]))
                })?;
                if w_t.dims.len() != 2 {
                    return Err(OptError::InvalidConfig("ONNX Gemm weight must be 2D".into()));
                }
                let (in_dim, out_dim, weights) = if node.trans_b != 0 {
                    // Stored as [out_dim, in_dim] -> already row-major for DenseLayer!
                    (w_t.dims[1], w_t.dims[0], w_t.values.clone())
                } else {
                    // Stored as [in_dim, out_dim] -> transpose to [out_dim, in_dim]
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
                let bias = if let Some(b_name) = node.inputs.get(2) {
                    tensors
                        .get(b_name)
                        .map(|t| t.values.clone())
                        .unwrap_or_else(|| vec![0.0; out_dim])
                } else {
                    vec![0.0; out_dim]
                };
                layers.push(DenseLayer {
                    in_dim,
                    out_dim,
                    weights,
                    bias,
                    activation: Activation::Linear,
                });
            }
            "MatMul" => {
                if node.inputs.len() < 2 {
                    return Err(OptError::InvalidConfig("ONNX MatMul missing weight input".into()));
                }
                let w_t = tensors.get(&node.inputs[1]).ok_or_else(|| {
                    OptError::InvalidConfig(format!("ONNX missing MatMul weight '{}'", node.inputs[1]))
                })?;
                if w_t.dims.len() != 2 {
                    return Err(OptError::InvalidConfig("ONNX MatMul weight must be 2D".into()));
                }
                let id = w_t.dims[0];
                let od = w_t.dims[1];
                let mut tr = vec![0.0f32; id * od];
                for i in 0..id {
                    for o in 0..od {
                        tr[o * id + i] = w_t.values[i * od + o];
                    }
                }
                layers.push(DenseLayer {
                    in_dim: id,
                    out_dim: od,
                    weights: tr,
                    bias: vec![0.0; od],
                    activation: Activation::Linear,
                });
            }
            "Add" => {
                if let Some(last) = layers.last_mut() {
                    for inp in &node.inputs {
                        if let Some(bt) = tensors.get(inp) {
                            if bt.values.len() == last.out_dim {
                                last.bias = bt.values.clone();
                            }
                        }
                    }
                }
            }
            "Relu" => {
                if let Some(last) = layers.last_mut() {
                    last.activation = Activation::Relu;
                }
            }
            "Tanh" => {
                if let Some(last) = layers.last_mut() {
                    last.activation = Activation::Tanh;
                }
            }
            other => {
                return Err(OptError::InvalidConfig(format!(
                    "unsupported ONNX op '{other}' (expected MLP: Gemm/MatMul, Add, Relu, Tanh)"
                )));
            }
        }
    }

    Ok(MlpPolicy {
        name,
        format: "onnx".into(),
        layers,
    })
}
