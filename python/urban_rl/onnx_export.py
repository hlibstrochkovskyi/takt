"""Zero-dependency ONNX (opset 17) & JSON exporter for MLP RL policies.

Exports standard ONNX `ModelProto -> GraphProto -> Gemm(transB=1) + Relu/Tanh`
files directly loadable by both Rust `transit_opt::MlpPolicy::load_from_path`
and standard `onnx` / `onnxruntime` toolchains.
"""

from __future__ import annotations

import json
import math
import struct
from pathlib import Path
from typing import Sequence

MAX_MLP_LAYERS = 8
MAX_LAYER_WIDTH = 2048
VALID_ACTIVATIONS = ("Linear", "Relu", "Tanh")


def _validate_layers(layers: Sequence[dict]) -> list[dict]:
    if not layers or len(layers) > MAX_MLP_LAYERS:
        raise ValueError(f"MLP must have 1..={MAX_MLP_LAYERS} layers, got {len(layers)}")

    validated: list[dict] = []
    prev_out: int | None = None
    for idx, layer in enumerate(layers):
        in_dim = int(layer["in_dim"])
        out_dim = int(layer["out_dim"])
        if in_dim <= 0 or in_dim > MAX_LAYER_WIDTH or out_dim <= 0 or out_dim > MAX_LAYER_WIDTH:
            raise ValueError(
                f"layer {idx} dims {in_dim}x{out_dim} out of valid range 1..={MAX_LAYER_WIDTH}"
            )
        if prev_out is not None and in_dim != prev_out:
            raise ValueError(
                f"layer {idx} in_dim={in_dim} does not match previous out_dim={prev_out}"
            )
        prev_out = out_dim

        act = layer["activation"]
        if act not in VALID_ACTIVATIONS:
            raise ValueError(
                f"layer {idx} has unsupported activation {act!r} (expected one of {VALID_ACTIVATIONS})"
            )

        weights = [float(x) for x in layer["weights"]]
        bias = [float(x) for x in layer["bias"]]
        if len(weights) != in_dim * out_dim:
            raise ValueError(
                f"layer {idx} expected {in_dim * out_dim} weights, got {len(weights)}"
            )
        if len(bias) != out_dim:
            raise ValueError(f"layer {idx} expected {out_dim} bias values, got {len(bias)}")
        if any(not math.isfinite(x) for x in weights) or any(not math.isfinite(x) for x in bias):
            raise ValueError(f"layer {idx} contains non-finite weights or bias values")

        validated.append(
            {
                "in_dim": in_dim,
                "out_dim": out_dim,
                "weights": weights,
                "bias": bias,
                "activation": act,
            }
        )
    return validated


def _encode_varint(value: int) -> bytes:
    if value < 0:
        value &= (1 << 64) - 1
    out = bytearray()
    while True:
        b = value & 0x7F
        value >>= 7
        if value:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def _field_varint(field_num: int, value: int) -> bytes:
    return _encode_varint((field_num << 3) | 0) + _encode_varint(value)


def _field_bytes(field_num: int, payload: bytes) -> bytes:
    return _encode_varint((field_num << 3) | 2) + _encode_varint(len(payload)) + payload


def _field_str(field_num: int, text: str) -> bytes:
    return _field_bytes(field_num, text.encode("utf-8"))


def _tensor_proto(name: str, dims: Sequence[int], values: Sequence[float]) -> bytes:
    buf = bytearray()
    for d in dims:
        buf.extend(_field_varint(1, int(d)))
    buf.extend(_field_varint(2, 1))  # TensorProto.DataType.FLOAT = 1
    buf.extend(_field_str(8, name))
    raw = struct.pack(f"<{len(values)}f", *[float(v) for v in values])
    buf.extend(_field_bytes(9, raw))
    return bytes(buf)


def _attr_int(name: str, val: int) -> bytes:
    # AttributeProto: name(1), i(3), type(20)=INT(2)
    return _field_str(1, name) + _field_varint(3, val) + _field_varint(20, 2)


def _node_proto(
    op_type: str,
    inputs: Sequence[str],
    outputs: Sequence[str],
    attrs: Sequence[bytes] = (),
) -> bytes:
    buf = bytearray()
    for inp in inputs:
        buf.extend(_field_str(1, inp))
    for out in outputs:
        buf.extend(_field_str(2, out))
    buf.extend(_field_str(4, op_type))
    for a in attrs:
        buf.extend(_field_bytes(5, a))
    return bytes(buf)


def _value_info_proto(name: str, dim: int) -> bytes:
    # ValueInfoProto -> TypeProto(2) -> Tensor(1) -> elem_type(1)=FLOAT, shape(2) -> dim(1)
    dim_batch = _field_varint(1, 1)
    dim_feat = _field_varint(1, dim)
    shape = _field_bytes(1, dim_batch) + _field_bytes(1, dim_feat)
    tensor_type = _field_varint(1, 1) + _field_bytes(2, shape)
    type_proto = _field_bytes(1, tensor_type)
    return _field_str(1, name) + _field_bytes(2, type_proto)


def export_mlp_to_onnx(
    layers: Sequence[dict],
    out_path: str | Path,
    model_name: str = "urban_transit_policy",
) -> Path:
    """Exports a validated list of dense layers `[{in_dim, out_dim, weights, bias, activation}]` to `.onnx`."""
    valid_layers = _validate_layers(layers)
    out = Path(out_path)
    out.parent.mkdir(parents=True, exist_ok=True)

    graph = bytearray()
    prev_tensor = "obs"

    for idx, layer in enumerate(valid_layers):
        w_name = f"W{idx}"
        b_name = f"b{idx}"
        act = layer["activation"]
        gemm_out = (
            f"h{idx}_pre"
            if act != "Linear"
            else ("logits" if idx + 1 == len(valid_layers) else f"h{idx}")
        )
        gemm = _node_proto(
            "Gemm",
            [prev_tensor, w_name, b_name],
            [gemm_out],
            [_attr_int("transB", 1)],
        )
        graph.extend(_field_bytes(1, gemm))
        prev_tensor = gemm_out

        if act in ("Relu", "Tanh"):
            act_out = "logits" if idx + 1 == len(valid_layers) else f"h{idx}_act"
            act_node = _node_proto(act, [prev_tensor], [act_out])
            graph.extend(_field_bytes(1, act_node))
            prev_tensor = act_out

    graph.extend(_field_str(2, model_name))

    for idx, layer in enumerate(valid_layers):
        in_dim = layer["in_dim"]
        out_dim = layer["out_dim"]
        wt = _tensor_proto(f"W{idx}", [out_dim, in_dim], layer["weights"])
        bt = _tensor_proto(f"b{idx}", [out_dim], layer["bias"])
        graph.extend(_field_bytes(5, wt))
        graph.extend(_field_bytes(5, bt))

    # Graph input & output value_info
    graph.extend(_field_bytes(11, _value_info_proto("obs", valid_layers[0]["in_dim"])))
    graph.extend(_field_bytes(12, _value_info_proto(prev_tensor, valid_layers[-1]["out_dim"])))

    # ModelProto: ir_version(1)=9, producer_name(2), graph(7), opset_import(8)={version:17}
    opset = _field_varint(2, 17)
    model = (
        _field_varint(1, 9)
        + _field_str(2, "urban-mobility-rl")
        + _field_bytes(7, bytes(graph))
        + _field_bytes(8, opset)
    )
    out.write_bytes(model)
    return out


def export_mlp_to_json(
    layers: Sequence[dict],
    out_path: str | Path,
    model_name: str = "urban_transit_policy",
) -> Path:
    valid_layers = _validate_layers(layers)
    out = Path(out_path)
    out.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "name": model_name,
        "format": "json",
        "layers": valid_layers,
    }
    out.write_text(json.dumps(payload), encoding="utf-8")
    return out
