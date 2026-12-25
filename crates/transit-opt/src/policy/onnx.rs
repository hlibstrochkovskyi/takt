//! Reader for the few parts of the ONNX format that a sequential perceptron needs. Files come from
//! outside, so sizes, shapes and the order of the operations are checked.

use super::{
    Activation, DenseLayer, MlpPolicy, MAX_LAYER_WIDTH, MAX_POLICY_FILE_BYTES, MAX_TOTAL_PARAMS,
};
use crate::config::OptError;
use std::collections::{BTreeMap, BTreeSet};

const MAX_ONNX_NODES: usize = 64;
const MAX_ONNX_TENSORS: usize = 64;
const MAX_ONNX_ATTRS: usize = 32;
const ONNX_TENSOR_FLOAT: i32 = 1;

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

/// Reads a perceptron made of `Gemm` or `MatMul` + `Add`, `Relu` and `Tanh` in one chain from the
/// input to the output of the graph.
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
