//! The messages of the ONNX format (<https://github.com/onnx/onnx/blob/main/onnx/onnx.proto>) as
//! far as a perceptron uses them. Fields without a meaning here are skipped.

use super::wire::{read_varint, text, Fields, Value};
use crate::config::OptError;
use crate::policy::{invalid, MAX_LAYER_WIDTH};
use std::collections::BTreeMap;

const TYPE_FLOAT: u64 = 1;
/// More than any perceptron with the permitted number of layers has.
const MAX_NODES: usize = 64;

/// A constant of the graph.
#[derive(Default)]
pub(super) struct Tensor {
    name: String,
    pub(super) dims: Vec<usize>,
    pub(super) values: Vec<f32>,
    data_type: u64,
    /// Zero if the values are in this file.
    data_location: u64,
}

impl Tensor {
    fn parse(message: &[u8]) -> Result<Self, OptError> {
        let mut t = Self::default();
        let mut raw = None;
        for field in Fields::of(message) {
            match field? {
                (1, Value::Varint(dim)) => t.add_dim(dim),
                (1, Value::Bytes(mut packed)) => {
                    while !packed.is_empty() {
                        t.add_dim(read_varint(&mut packed)?);
                    }
                }
                (2, Value::Varint(data_type)) => t.data_type = data_type,
                (4, Value::Fixed32(value)) => t.values.push(f32::from_le_bytes(value)),
                (4, Value::Bytes(packed)) => t.add_values(packed)?,
                (8, Value::Bytes(name)) => t.name = text(name)?,
                (9, Value::Bytes(bytes)) => raw = Some(bytes),
                (14, Value::Varint(location)) => t.data_location = location,
                _ => {}
            }
        }
        if let Some(raw) = raw.filter(|_| t.data_type == TYPE_FLOAT) {
            if !t.values.is_empty() {
                return Err(invalid(format!(
                    "ONNX tensor '{}' has its values twice",
                    t.name
                )));
            }
            t.add_values(raw)?;
        }
        Ok(t)
    }

    /// Negative and other impossible sizes become too large ones, which `check` rejects.
    fn add_dim(&mut self, dim: u64) {
        self.dims.push(usize::try_from(dim).unwrap_or(usize::MAX));
    }

    fn add_values(&mut self, bytes: &[u8]) -> Result<(), OptError> {
        let (values, rest) = bytes.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(invalid(format!(
                "values of ONNX tensor '{}' are cut off",
                self.name
            )));
        }
        self.values
            .extend(values.iter().map(|&v| f32::from_le_bytes(v)));
        Ok(())
    }

    /// Checks that the tensor has `rank` dimensions of a permitted size and all its values.
    pub(super) fn check(&self, rank: usize) -> Result<(), OptError> {
        let problem = if self.data_location != 0 {
            "is stored in another file"
        } else if self.data_type != TYPE_FLOAT {
            "does not consist of 32-bit floats"
        } else if self.dims.len() != rank {
            "has the wrong number of dimensions"
        } else if self.dims.iter().any(|d| !(1..=MAX_LAYER_WIDTH).contains(d)) {
            "is too large or empty"
        } else if self.values.len() != self.dims.iter().product::<usize>() {
            "does not have as many values as its dimensions say"
        } else if self.values.iter().any(|v| !v.is_finite()) {
            "contains infinite or undefined values"
        } else {
            return Ok(());
        };
        Err(invalid(format!(
            "ONNX tensor '{}' {problem} ({:?})",
            self.name, self.dims
        )))
    }
}

/// An operation of the graph.
pub(super) struct Node {
    pub(super) op: String,
    pub(super) inputs: Vec<String>,
    pub(super) output: String,
    pub(super) trans_a: bool,
    pub(super) trans_b: bool,
    pub(super) alpha: f32,
    pub(super) beta: f32,
}

impl Node {
    fn parse(message: &[u8]) -> Result<Self, OptError> {
        let mut node = Self {
            op: String::new(),
            inputs: Vec::new(),
            output: String::new(),
            trans_a: false,
            trans_b: false,
            alpha: 1.0,
            beta: 1.0,
        };
        let mut outputs = Vec::new();
        for field in Fields::of(message) {
            match field? {
                (1, Value::Bytes(name)) => node.inputs.push(text(name)?),
                (2, Value::Bytes(name)) => outputs.push(text(name)?),
                (4, Value::Bytes(op)) => node.op = text(op)?,
                (5, Value::Bytes(attribute)) => node.add_attribute(attribute)?,
                (7, Value::Bytes(domain)) if !matches!(domain, b"" | b"ai.onnx") => {
                    return Err(invalid(
                        "ONNX file uses operations that are not part of ONNX",
                    ));
                }
                _ => {}
            }
        }
        node.output = match <[String; 1]>::try_from(outputs) {
            Ok([output]) if !output.is_empty() => output,
            _ => return Err(invalid(format!("ONNX {} must have one output", node.op))),
        };
        Ok(node)
    }

    fn add_attribute(&mut self, message: &[u8]) -> Result<(), OptError> {
        let mut name = String::new();
        let (mut float, mut integer) = (1.0, 0);
        for field in Fields::of(message) {
            match field? {
                (1, Value::Bytes(bytes)) => name = text(bytes)?,
                (2, Value::Fixed32(value)) => float = f32::from_le_bytes(value),
                (3, Value::Varint(value)) => integer = value,
                _ => {}
            }
        }
        match name.as_str() {
            "transA" => self.trans_a = integer != 0,
            "transB" => self.trans_b = integer != 0,
            "alpha" => self.alpha = float,
            "beta" => self.beta = float,
            _ => return Err(invalid(format!("unknown attribute '{name}' in ONNX file"))),
        }
        Ok(())
    }
}

pub(super) struct Graph {
    pub(super) nodes: Vec<Node>,
    pub(super) constants: BTreeMap<String, Tensor>,
    pub(super) input: String,
    pub(super) output: String,
}

impl Graph {
    /// Reads the graph of a model.
    pub(super) fn of_model(model: &[u8]) -> Result<Self, OptError> {
        let mut graph = None;
        for field in Fields::of(model) {
            if let (7, Value::Bytes(message)) = field? {
                if graph.replace(message).is_some() {
                    return Err(invalid("ONNX file has more than one graph"));
                }
            }
        }
        Self::parse(graph.ok_or_else(|| invalid("ONNX file has no graph"))?)
    }

    fn parse(message: &[u8]) -> Result<Self, OptError> {
        let mut nodes = Vec::new();
        let mut constants = BTreeMap::new();
        let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
        for field in Fields::of(message) {
            match field? {
                (1, Value::Bytes(node)) => nodes.push(Node::parse(node)?),
                (5, Value::Bytes(tensor)) => {
                    let tensor = Tensor::parse(tensor)?;
                    if constants.insert(tensor.name.clone(), tensor).is_some() {
                        return Err(invalid("two tensors in ONNX file have the same name"));
                    }
                }
                (11, Value::Bytes(value)) => inputs.push(value_name(value)?),
                (12, Value::Bytes(value)) => outputs.push(value_name(value)?),
                _ => {}
            }
            if nodes.len() > MAX_NODES {
                return Err(invalid(format!(
                    "ONNX graph has more than {MAX_NODES} operations"
                )));
            }
        }
        // Some programs list the constants among the inputs.
        inputs.retain(|name| !constants.contains_key(name));
        Ok(Self {
            nodes,
            constants,
            input: only(inputs, "input")?,
            output: only(outputs, "output")?,
        })
    }
}

/// Name of an input or output of the graph.
fn value_name(message: &[u8]) -> Result<String, OptError> {
    let mut name = String::new();
    for field in Fields::of(message) {
        if let (1, Value::Bytes(bytes)) = field? {
            name = text(bytes)?;
        }
    }
    Ok(name)
}

fn only(names: Vec<String>, what: &str) -> Result<String, OptError> {
    let count = names.len();
    let [name] = <[String; 1]>::try_from(names)
        .map_err(|_| invalid(format!("ONNX graph must have one {what}, not {count}")))?;
    Ok(name)
}
