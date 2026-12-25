//! Reader for the few parts of the ONNX format that a sequential perceptron needs. Files come from
//! outside, so sizes, shapes and the order of the operations are checked.

mod messages;
mod wire;

use super::{invalid, Activation, DenseLayer, MlpPolicy, MAX_POLICY_FILE_BYTES};
use crate::config::OptError;
use messages::{Graph, Node, Tensor};
use std::collections::BTreeMap;

/// Reads a perceptron made of `Gemm` or `MatMul` + `Add`, `Relu` and `Tanh` in one chain from the
/// input to the output of the graph.
pub fn parse_onnx_mlp(bytes: &[u8], name: String) -> Result<MlpPolicy, OptError> {
    if bytes.len() as u64 > MAX_POLICY_FILE_BYTES {
        return Err(invalid(format!(
            "ONNX file exceeds {MAX_POLICY_FILE_BYTES} bytes"
        )));
    }
    let graph = Graph::of_model(bytes)?;
    let mut chain = Chain {
        constants: &graph.constants,
        tensor: graph.input,
        layers: Vec::new(),
    };
    let mut remaining: Vec<&Node> = graph.nodes.iter().collect();
    while !remaining.is_empty() {
        let (next, others): (Vec<&Node>, Vec<&Node>) = remaining
            .into_iter()
            .partition(|node| node.inputs.contains(&chain.tensor));
        let [node] = next[..] else {
            return Err(invalid(format!(
                "ONNX graph is not a single chain: {} operations use '{}'",
                next.len(),
                chain.tensor
            )));
        };
        if others.iter().any(|other| other.output == node.output) {
            return Err(invalid(format!(
                "'{}' is computed twice in ONNX graph",
                node.output
            )));
        }
        chain.append(node)?;
        remaining = others;
    }
    if chain.tensor != graph.output {
        return Err(invalid(format!(
            "ONNX graph ends with '{}' instead of its output '{}'",
            chain.tensor, graph.output
        )));
    }

    let layers = chain.layers.into_iter().map(|l| l.layer).collect();
    let policy = MlpPolicy {
        name,
        format: "onnx".into(),
        layers,
    };
    policy.validate()?;
    Ok(policy)
}

/// The layers up to the operation that was read last.
struct Chain<'a> {
    constants: &'a BTreeMap<String, Tensor>,
    /// Output of the last operation.
    tensor: String,
    layers: Vec<Layer>,
}

struct Layer {
    layer: DenseLayer,
    has_bias: bool,
    has_activation: bool,
}

impl Chain<'_> {
    fn append(&mut self, node: &Node) -> Result<(), OptError> {
        match node.op.as_str() {
            "Gemm" | "MatMul" => self.start_layer(node)?,
            "Add" => self.add_bias(node)?,
            "Relu" => self.activate(node, Activation::Relu)?,
            "Tanh" => self.activate(node, Activation::Tanh)?,
            other => {
                return Err(invalid(format!(
                    "ONNX operation '{other}' is not supported"
                )))
            }
        }
        self.tensor.clone_from(&node.output);
        Ok(())
    }

    /// Adds a layer that multiplies by a matrix, and adds a bias in the case of `Gemm`.
    fn start_layer(&mut self, node: &Node) -> Result<(), OptError> {
        let (input, matrix, bias) = match (node.op.as_str(), node.inputs.as_slice()) {
            ("Gemm", [input, matrix, bias]) if !bias.is_empty() => (input, matrix, Some(bias)),
            ("Gemm", [input, matrix, _]) | (_, [input, matrix]) => (input, matrix, None),
            _ => return Err(wrong_inputs(node)),
        };
        if *input != self.tensor {
            return Err(wrong_inputs(node));
        }
        if node.trans_a || !node.alpha.is_finite() || !node.beta.is_finite() {
            return Err(invalid(format!(
                "ONNX {} with unsupported attributes",
                node.op
            )));
        }

        let matrix = self.constant(matrix, 2)?;
        let (rows, columns) = (matrix.dims[0], matrix.dims[1]);
        let (in_dim, out_dim, mut weights) = if node.trans_b {
            (columns, rows, matrix.values.clone())
        } else {
            let by_output = (0..columns).flat_map(|c| (0..rows).map(move |r| r * columns + c));
            (rows, columns, by_output.map(|i| matrix.values[i]).collect())
        };
        weights.iter_mut().for_each(|w| *w *= node.alpha);
        let has_bias = bias.is_some();
        let bias = match bias {
            Some(name) => self
                .bias(name, out_dim)?
                .iter()
                .map(|b| b * node.beta)
                .collect(),
            None => vec![0.0; out_dim],
        };
        let layer = DenseLayer {
            in_dim,
            out_dim,
            weights,
            bias,
            activation: Activation::Linear,
        };
        self.layers.push(Layer {
            layer,
            has_bias,
            has_activation: false,
        });
        Ok(())
    }

    fn add_bias(&mut self, node: &Node) -> Result<(), OptError> {
        let name = match node.inputs.as_slice() {
            [input, bias] | [bias, input] if *input == self.tensor => bias,
            _ => return Err(wrong_inputs(node)),
        };
        let width = match self.layers.last() {
            Some(last) if !last.has_bias && !last.has_activation => last.layer.out_dim,
            _ => return Err(invalid("ONNX Add must follow a product without a bias")),
        };
        let bias = self.bias(name, width)?.to_vec();
        if let Some(last) = self.layers.last_mut() {
            last.layer.bias = bias;
            last.has_bias = true;
        }
        Ok(())
    }

    fn activate(&mut self, node: &Node, activation: Activation) -> Result<(), OptError> {
        if node.inputs.len() != 1 {
            return Err(wrong_inputs(node));
        }
        match self.layers.last_mut() {
            Some(last) if !last.has_activation => {
                last.layer.activation = activation;
                last.has_activation = true;
                Ok(())
            }
            _ => Err(invalid(format!(
                "ONNX {} must follow a linear layer",
                node.op
            ))),
        }
    }

    fn constant(&self, name: &str, rank: usize) -> Result<&Tensor, OptError> {
        let tensor = self.constants.get(name);
        let tensor = tensor.ok_or_else(|| invalid(format!("'{name}' is not a constant")))?;
        tensor.check(rank)?;
        Ok(tensor)
    }

    fn bias(&self, name: &str, width: usize) -> Result<&[f32], OptError> {
        let values = &self.constant(name, 1)?.values;
        if values.len() != width {
            let length = values.len();
            return Err(invalid(format!(
                "bias '{name}' has {length} values, expected {width}"
            )));
        }
        Ok(values)
    }
}

fn wrong_inputs(node: &Node) -> OptError {
    invalid(format!(
        "ONNX {} cannot have the inputs {:?}",
        node.op, node.inputs
    ))
}
