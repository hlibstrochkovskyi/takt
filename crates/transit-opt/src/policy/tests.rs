use super::*;

fn enc_varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
    out
}

fn f_varint(field: u64, val: u64) -> Vec<u8> {
    let mut out = enc_varint(field << 3);
    out.extend(enc_varint(val));
    out
}

fn f_bytes(field: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = enc_varint((field << 3) | 2);
    out.extend(enc_varint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn f_str(field: u64, s: &str) -> Vec<u8> {
    f_bytes(field, s.as_bytes())
}

fn f_float(field: u64, v: f32) -> Vec<u8> {
    let mut out = enc_varint((field << 3) | 5);
    out.extend_from_slice(&v.to_le_bytes());
    out
}

fn attr_int(name: &str, v: i64) -> Vec<u8> {
    let mut b = f_str(1, name);
    b.extend(f_varint(3, v as u64));
    b.extend(f_varint(20, 2));
    b
}

fn attr_float(name: &str, v: f32) -> Vec<u8> {
    let mut b = f_str(1, name);
    b.extend(f_float(2, v));
    b.extend(f_varint(20, 1));
    b
}

fn tensor_f32(name: &str, dims: &[i64], vals: &[f32]) -> Vec<u8> {
    let mut b = Vec::new();
    for &d in dims {
        b.extend(f_varint(1, d as u64));
    }
    b.extend(f_varint(2, 1));
    b.extend(f_str(8, name));
    let mut raw = Vec::with_capacity(vals.len() * 4);
    for &v in vals {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    b.extend(f_bytes(9, &raw));
    b
}

fn node(op: &str, ins: &[&str], outs: &[&str], attrs: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    for &i in ins {
        b.extend(f_str(1, i));
    }
    for &o in outs {
        b.extend(f_str(2, o));
    }
    b.extend(f_str(4, op));
    for a in attrs {
        b.extend(f_bytes(5, a));
    }
    b
}

fn wrap_model(nodes: &[Vec<u8>], inits: &[Vec<u8>], inp: &str, outp: &str) -> Vec<u8> {
    let mut g = Vec::new();
    for n in nodes {
        g.extend(f_bytes(1, n));
    }
    for t in inits {
        g.extend(f_bytes(5, t));
    }
    g.extend(f_bytes(11, &f_str(1, inp)));
    g.extend(f_bytes(12, &f_str(1, outp)));
    f_bytes(7, &g)
}

fn floats(name: &str, dims: [usize; 2], value: f32) -> Vec<u8> {
    tensor_f32(
        name,
        &dims.map(|d| d as i64),
        &vec![value; dims[0] * dims[1]],
    )
}

fn bias(name: &str, len: usize, value: f32) -> Vec<u8> {
    tensor_f32(name, &[len as i64], &vec![value; len])
}

fn parse(nodes: &[Vec<u8>], tensors: &[Vec<u8>]) -> Result<MlpPolicy, OptError> {
    parse_onnx_mlp(
        &wrap_model(nodes, tensors, "obs", "logits"),
        "test.onnx".into(),
    )
}

#[test]
fn a_perceptron_computes_what_its_onnx_file_says() {
    const HIDDEN: usize = 4;
    let first = [attr_int("transB", 1), attr_float("alpha", 0.5)];
    let nodes = [
        node("Gemm", &["obs", "W0", "b0"], &["h0"], &first),
        node("Relu", &["h0"], &["h0_act"], &[]),
        node(
            "Gemm",
            &["h0_act", "W1", "b1"],
            &["logits"],
            &[attr_int("transB", 1)],
        ),
    ];
    let tensors = [
        floats("W0", [HIDDEN, RL_OBS_DIM], 0.2),
        bias("b0", HIDDEN, 0.1),
        floats("W1", [RL_ACTION_DIM, HIDDEN], 0.3),
        bias("b1", RL_ACTION_DIM, -0.2),
    ];
    let logits = parse(&nodes, &tensors)
        .unwrap()
        .forward_logits(&[1.0; RL_OBS_DIM])
        .unwrap();
    assert_eq!(logits.len(), RL_ACTION_DIM);
    let hidden = 0.5 * (RL_OBS_DIM as f32 * 0.2) + 0.1;
    assert!(
        (logits[0] - (4.0 * 0.3 * hidden - 0.2)).abs() < 1e-4,
        "{}",
        logits[0]
    );
}

#[test]
fn tensors_of_the_wrong_size_are_rejected() {
    let product = [node("MatMul", &["obs", "W0"], &["logits"], &[])];
    let truncated = tensor_f32("W0", &[RL_OBS_DIM as i64, RL_ACTION_DIM as i64], &[]);
    assert!(parse(&product, &[truncated]).is_err());
    let huge = tensor_f32("W0", &[1i64 << 31, 1i64 << 31], &[]);
    assert!(parse(&product, &[huge]).is_err());
}

#[test]
fn graphs_that_are_not_a_simple_chain_are_rejected() {
    let unused_output = [
        node(
            "Gemm",
            &["obs", "W0", "b0"],
            &["logits"],
            &[attr_int("transB", 1)],
        ),
        node("Relu", &["logits"], &["debug"], &[]),
    ];
    let transposed = floats("W0", [RL_ACTION_DIM, RL_OBS_DIM], 0.1);
    let offset = bias("b0", RL_ACTION_DIM, -1.0);
    assert!(parse(&unused_output, &[transposed.clone(), offset.clone()]).is_err());

    let add_after_activation = [
        node("MatMul", &["obs", "W0"], &["pre"], &[]),
        node("Relu", &["pre"], &["act"], &[]),
        node("Add", &["act", "b0"], &["logits"], &[]),
    ];
    let plain = floats("W0", [RL_OBS_DIM, RL_ACTION_DIM], 0.1);
    assert!(parse(&add_after_activation, &[plain, offset]).is_err());

    let attributes = [attr_int("transA", 1), attr_int("transB", 1)];
    let transposed_input = [node("Gemm", &["obs", "W0"], &["logits"], &attributes)];
    assert!(parse(&transposed_input, &[transposed]).is_err());
}

#[test]
fn only_possible_actions_are_chosen() {
    let layer = DenseLayer {
        in_dim: RL_OBS_DIM,
        out_dim: RL_ACTION_DIM,
        weights: vec![0.0; RL_OBS_DIM * RL_ACTION_DIM],
        bias: (0..RL_ACTION_DIM).map(|a| a as f32).collect(),
        activation: Activation::Linear,
    };
    let policy = MlpPolicy {
        name: "test".into(),
        format: "json".into(),
        layers: vec![layer],
    };
    policy.validate().unwrap();
    let mut mask = vec![false; RL_ACTION_DIM];
    mask[3] = true;
    mask[7] = true;
    let mut rng = SplitMix64::new(1);
    let obs = [0.0; RL_OBS_DIM];
    assert_eq!(policy.select_action(&obs, &mask, 0.0, &mut rng).unwrap(), 7);
    let draws: Vec<usize> = (0..200)
        .map(|_| policy.select_action(&obs, &mask, 4.0, &mut rng).unwrap())
        .collect();
    assert!(draws.contains(&3) && draws.contains(&7));
    assert!(draws.iter().all(|a| [3, 7].contains(a)));
}
