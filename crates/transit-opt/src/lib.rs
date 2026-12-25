pub mod config;
pub mod corridors;
pub mod pareto;
pub mod policy;
pub mod rl_env;
pub mod solver;

pub use config::{
    ObjectiveWeights, OptError, OptProgressSink, OptimizationResult, OptimizerConfig,
    OptimizerProgress, ParetoAlternative, PreviewLine, ScenarioDiff,
};
pub use corridors::{
    corridor_role_allows_mode, discover_candidate_corridors,
    discover_candidate_corridors_with_flows, discover_major_hubs, find_best_depot_site,
    pick_depot_site_near, precompute_depot_sites, CandidateCorridor, CorridorRole,
    CorridorRouteCache,
};
pub use policy::{
    parse_json_mlp, parse_onnx_mlp, Activation, DenseLayer, MlpPolicy, PolicySummary,
};
pub use rl_env::{
    RlResetResponse, RlStepResponse, TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM, RL_TOP_CORRIDORS,
};
pub use solver::{optimize_transit_network, optimize_transit_network_with_policy};

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use core_types::MetersXY;
    use demand_gen::{generate_demand, DemandConfig};
    use econ_model::{BudgetMode, EconConfig};
    use sim_engine::SimConfig;
    use transit_model::{LockState, TransitMode, TransitNetwork};

    #[test]
    fn lock_and_optimize_preserves_locked_lines_and_produces_feasible_pareto_front() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                seed: 77,
                ..Default::default()
            },
        )
        .unwrap();

        // User draws and LOCKS a custom Metro line M-User!
        let mut base = TransitNetwork::default();
        base.add_depot(
            &city,
            "User Metro Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-1500.0, 1500.0),
            20,
        );
        let locked_id = base
            .add_line_from_waypoints(
                &city,
                "M-User".into(),
                TransitMode::Metro,
                &[
                    MetersXY::new(-1500.0, 0.0),
                    MetersXY::new(0.0, 0.0),
                    MetersXY::new(1500.0, 0.0),
                ],
                false,
                false,
                LockState::ManualLocked,
                None,
            )
            .unwrap();

        let opt_cfg = OptimizerConfig {
            econ: EconConfig::default(), // InfiniteSandbox
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![TransitMode::Bus, TransitMode::Brt, TransitMode::Tram],
            max_new_lines: 4,
            max_iterations: 16,
            pareto_count: 4,
            seed: 99,
        };

        let res = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            None,
            None,
        )
        .unwrap();

        assert!(!res.alternatives.is_empty());
        assert!(res.evaluated_candidates >= 15);
        for alt in &res.alternatives {
            // Locked user line MUST be preserved untouched in every single Pareto alternative!
            assert!(
                alt.network
                    .lines
                    .iter()
                    .any(|l| l.id == locked_id && l.name == "M-User" && l.lock_state.is_locked()),
                "alternative '{}' dropped locked line!",
                alt.label
            );
            assert!(
                alt.is_feasible,
                "alternative '{}' has engineering errors: {:?}",
                alt.label, alt.validation.issues
            );
        }
        // Alternatives are ordered by increasing Net NPV cost
        for w in res.alternatives.windows(2) {
            assert!(w[0].economics.npv_net_cost_m <= w[1].economics.npv_net_cost_m + 1e-3);
        }
    }

    #[test]
    fn realistic_budget_mode_enforces_capex_and_opex_ceilings() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                seed: 88,
                ..Default::default()
            },
        )
        .unwrap();

        let base = TransitNetwork::default();
        let opt_cfg = OptimizerConfig {
            econ: EconConfig {
                budget_mode: BudgetMode::RealisticBudget {
                    max_capex_m: 120.0, // Too small for Metro, fits Bus + BRT cleanly!
                    max_annual_opex_m: 30.0,
                },
                horizon_years: 25,
                discount_rate: 0.04,
                fare_per_boarding_usd: 1.75,
                include_farebox_revenue: true,
                regional_cost_mult: 1.0,
            },
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![
                TransitMode::Bus,
                TransitMode::Brt,
                TransitMode::Tram,
                TransitMode::Metro,
            ],
            max_new_lines: 4,
            max_iterations: 18,
            pareto_count: 3,
            seed: 101,
        };

        let res = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            None,
            None,
        )
        .unwrap();

        assert!(!res.alternatives.is_empty());
        assert!(res.feasible_candidates > 0);
        for alt in &res.alternatives {
            assert!(
                alt.within_budget,
                "expected within-budget alternative, got CAPEX=${:.1}M OPEX=${:.1}M",
                alt.economics.capex_total_m, alt.economics.net_annual_subsidy_m
            );
            assert!(alt.economics.capex_total_m <= 120.01);
        }
    }

    #[test]
    fn regression_existing_editable_retained_locked_depot_untouched_and_impossible_budget_rejected()
    {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 10_000,
                seed: 55,
                ..Default::default()
            },
        )
        .unwrap();

        let mut base = TransitNetwork::default();
        let locked_depot_id = base.add_depot_raw(
            &city,
            "Existing Metro Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-1500.0, 1500.0),
            20,
            true, // Pre-existing depot -> $0 initial CAPEX!
        );
        let locked_m = base
            .add_line_from_waypoints(
                &city,
                "M-Locked".into(),
                TransitMode::Metro,
                &[MetersXY::new(-1500.0, 0.0), MetersXY::new(1500.0, 0.0)],
                false,
                false,
                LockState::ExistingLocked,
                None,
            )
            .unwrap();
        base.lines[0].depot_id = Some(locked_depot_id);

        // Add an ExistingEditable GTFS-style bus line (must NOT be silently deleted!)
        let bus_depot = base.add_depot_raw(
            &city,
            "Existing Bus Garage".into(),
            TransitMode::Bus,
            MetersXY::new(1500.0, -1500.0),
            25,
            true,
        );
        let editable_bus = base
            .add_line_from_waypoints(
                &city,
                "B-Existing".into(),
                TransitMode::Bus,
                &[MetersXY::new(0.0, -1500.0), MetersXY::new(0.0, 1500.0)],
                false,
                false,
                LockState::ExistingEditable,
                None,
            )
            .unwrap();
        base.lines[1].depot_id = Some(bus_depot);

        let opt_cfg = OptimizerConfig {
            econ: EconConfig::default(),
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![TransitMode::Bus, TransitMode::Brt],
            max_new_lines: 3,
            max_iterations: 12,
            pareto_count: 3,
            seed: 123,
        };
        let res = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            None,
            None,
        )
        .unwrap();

        for alt in &res.alternatives {
            let m_line = alt.network.lines.iter().find(|l| l.id == locked_m).unwrap();
            assert_eq!(
                m_line.depot_id,
                Some(locked_depot_id),
                "locked line depot_id must NEVER be overwritten!"
            );
            assert!(
                alt.network.lines.iter().any(|l| l.id == editable_bus),
                "ExistingEditable line must NOT be silently deleted!"
            );
        }

        // Impossible RealisticBudget ($0.01M annual OPEX cap with existing Metro+Bus) must return NoFeasibleSolution!
        let impossible_cfg = OptimizerConfig {
            econ: EconConfig {
                budget_mode: BudgetMode::RealisticBudget {
                    max_capex_m: 1.0,
                    max_annual_opex_m: 0.01,
                },
                include_farebox_revenue: false,
                ..Default::default()
            },
            max_new_lines: 2,
            max_iterations: 8,
            ..opt_cfg
        };
        let err = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &impossible_cfg,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, OptError::NoFeasibleSolution(_)),
            "expected NoFeasibleSolution under impossible budget, got {:?}",
            err
        );
    }

    #[test]
    fn rl_env_step_masking_and_hybrid_mlp_policy_optimization() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 10_000,
                seed: 21,
                ..Default::default()
            },
        )
        .unwrap();
        let base = TransitNetwork::default();
        let opt_cfg = OptimizerConfig {
            econ: EconConfig::default(),
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![TransitMode::Bus, TransitMode::Brt, TransitMode::Tram],
            max_new_lines: 4,
            max_iterations: 10,
            pareto_count: 3,
            seed: 42,
        };

        let mut env = TransitDesignEnv::new(
            city.clone(),
            &demand,
            &base,
            SimConfig::default(),
            None,
            opt_cfg.clone(),
            8,
        )
        .unwrap();
        let rst = env.reset();
        assert_eq!(rst.obs.len(), RL_OBS_DIM);
        assert_eq!(rst.action_mask.len(), RL_ACTION_DIM);
        // Metro actions (rel % 4 == 3) MUST be masked out because Metro is not in allowed_modes!
        for c in 0..RL_TOP_CORRIDORS {
            assert!(!rst.action_mask[1 + c * 4 + 3]);
        }

        // Step with a valid BRT action on corridor 0 (action = 1 + 0*4 + 1 = 2)
        let st = env.step(2);
        assert!(!st.terminated);
        assert!(st.metrics.transit_share_pct > 0.0);
        assert_eq!(env.current_network().lines.len(), 1);

        // Build a lightweight 2-layer MLP policy (48 -> 16 -> 29) and verify hybrid RL + ALNS optimization!
        let hidden = 16usize;
        let policy = MlpPolicy {
            name: "test-mlp".into(),
            format: "json".into(),
            layers: vec![
                DenseLayer {
                    in_dim: RL_OBS_DIM,
                    out_dim: hidden,
                    weights: vec![0.02f32; RL_OBS_DIM * hidden],
                    bias: vec![0.05f32; hidden],
                    activation: Activation::Relu,
                },
                DenseLayer {
                    in_dim: hidden,
                    out_dim: RL_ACTION_DIM,
                    weights: vec![0.01f32; hidden * RL_ACTION_DIM],
                    bias: (0..RL_ACTION_DIM)
                        .map(|a| if a == 2 || a == 6 { 1.5 } else { 0.0 })
                        .collect(),
                    activation: Activation::Linear,
                },
            ],
        };
        policy.validate().unwrap();

        let hybrid = optimize_transit_network_with_policy(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            Some(&policy),
            None,
            None,
        )
        .unwrap();
        assert!(!hybrid.alternatives.is_empty());
        assert!(hybrid.feasible_candidates > 0);

        // Verify exact reward telescoping (no positive-sum reward-farming cycle!) and latched done state
        let mut env2 =
            TransitDesignEnv::new(city, &demand, &base, SimConfig::default(), None, opt_cfg, 8)
                .unwrap();
        env2.reset();
        let s1 = env2.step(2); // Add BRT on corridor 0
        let s2 = env2.step(28); // Prune corridor 0 -> back to baseline!
        assert!(
            (s1.reward + s2.reward).abs() < 1e-6,
            "A -> B -> A cycle must sum to 0.0, got {} + {} = {}",
            s1.reward,
            s2.reward,
            s1.reward + s2.reward
        );
        let s3 = env2.step(0); // Finalize
        assert!(s3.terminated);
        assert!(s3.action_mask.iter().all(|&m| !m));
        assert!(
            s3.reward.abs() < 1e-9,
            "Finalize must not give fake +0.5 bonus"
        );
        let after_done = env2.step(2); // Must be strict no-op!
        assert!(after_done.terminated);
        assert_eq!(after_done.step_index, s3.step_index);
        assert_eq!(env2.current_network().lines.len(), 0);
    }

    #[test]
    fn onnx_parser_hardening_valid_dataflow_and_malformed_rejection() {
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
            let mut out = enc_varint((field << 3) | 0);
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
            b.extend(f_varint(2, 1)); // FLOAT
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

        // 1. Valid Gemm(transB=1, alpha=0.5, beta=1.0) -> Relu -> Gemm(transB=1)
        let h = 4usize;
        let w1 = vec![0.2f32; h * RL_OBS_DIM];
        let b1 = vec![0.1f32; h];
        let w2 = vec![0.3f32; RL_ACTION_DIM * h];
        let b2 = vec![-0.2f32; RL_ACTION_DIM];
        let valid_bytes = wrap_model(
            &[
                node(
                    "Gemm",
                    &["obs", "W0", "b0"],
                    &["h0"],
                    &[attr_int("transB", 1), attr_float("alpha", 0.5)],
                ),
                node("Relu", &["h0"], &["h0_act"], &[]),
                node(
                    "Gemm",
                    &["h0_act", "W1", "b1"],
                    &["logits"],
                    &[attr_int("transB", 1)],
                ),
            ],
            &[
                tensor_f32("W0", &[h as i64, RL_OBS_DIM as i64], &w1),
                tensor_f32("b0", &[h as i64], &b1),
                tensor_f32("W1", &[RL_ACTION_DIM as i64, h as i64], &w2),
                tensor_f32("b1", &[RL_ACTION_DIM as i64], &b2),
            ],
            "obs",
            "logits",
        );
        let parsed = parse_onnx_mlp(&valid_bytes, "valid.onnx".into()).unwrap();
        let obs = vec![1.0f32; RL_OBS_DIM];
        let logits = parsed.forward_logits(&obs).unwrap();
        assert_eq!(logits.len(), RL_ACTION_DIM);
        // Expected: h0 = relu(0.5 * (48 * 0.2) + 0.1) = 4.9; logits = 4 * (0.3 * 4.9) - 0.2 = 5.68
        assert!(
            (logits[0] - 5.68).abs() < 1e-4,
            "alpha=0.5 mismatch: {}",
            logits[0]
        );

        // 2. Reject truncated weight tensor WITHOUT panicking!
        let trunc_bytes = wrap_model(
            &[node("MatMul", &["obs", "W0"], &["logits"], &[])],
            &[tensor_f32(
                "W0",
                &[RL_OBS_DIM as i64, RL_ACTION_DIM as i64],
                &[],
            )],
            "obs",
            "logits",
        );
        assert!(parse_onnx_mlp(&trunc_bytes, "trunc.onnx".into()).is_err());

        // 3. Reject huge dims [2^31, 2^31] WITHOUT panicking or OOM!
        let huge_bytes = wrap_model(
            &[node("MatMul", &["obs", "W0"], &["logits"], &[])],
            &[tensor_f32("W0", &[1i64 << 31, 1i64 << 31], &[])],
            "obs",
            "logits",
        );
        assert!(parse_onnx_mlp(&huge_bytes, "huge.onnx".into()).is_err());

        // 4. Reject dangling unused Relu(logits) -> debug node!
        let dangling_bytes = wrap_model(
            &[
                node(
                    "Gemm",
                    &["obs", "W0", "b0"],
                    &["logits"],
                    &[attr_int("transB", 1)],
                ),
                node("Relu", &["logits"], &["debug"], &[]),
            ],
            &[
                tensor_f32(
                    "W0",
                    &[RL_ACTION_DIM as i64, RL_OBS_DIM as i64],
                    &vec![0.1; RL_ACTION_DIM * RL_OBS_DIM],
                ),
                tensor_f32("b0", &[RL_ACTION_DIM as i64], &vec![-1.0; RL_ACTION_DIM]),
            ],
            "obs",
            "logits",
        );
        assert!(parse_onnx_mlp(&dangling_bytes, "dangling.onnx".into()).is_err());

        // 5. Reject MatMul -> Relu -> Add (Add after activation cannot fold into linear layer!)
        let post_act_add = wrap_model(
            &[
                node("MatMul", &["obs", "W0"], &["pre"], &[]),
                node("Relu", &["pre"], &["act"], &[]),
                node("Add", &["act", "b0"], &["logits"], &[]),
            ],
            &[
                tensor_f32(
                    "W0",
                    &[RL_OBS_DIM as i64, RL_ACTION_DIM as i64],
                    &vec![0.1; RL_OBS_DIM * RL_ACTION_DIM],
                ),
                tensor_f32("b0", &[RL_ACTION_DIM as i64], &vec![-5.0; RL_ACTION_DIM]),
            ],
            "obs",
            "logits",
        );
        assert!(parse_onnx_mlp(&post_act_add, "order.onnx".into()).is_err());

        // 6. Reject transA != 0
        let trans_a_bytes = wrap_model(
            &[node(
                "Gemm",
                &["obs", "W0"],
                &["logits"],
                &[attr_int("transA", 1), attr_int("transB", 1)],
            )],
            &[tensor_f32(
                "W0",
                &[RL_ACTION_DIM as i64, RL_OBS_DIM as i64],
                &vec![0.1; RL_ACTION_DIM * RL_OBS_DIM],
            )],
            "obs",
            "logits",
        );
        assert!(parse_onnx_mlp(&trans_a_bytes, "transa.onnx".into()).is_err());
    }

    #[test]
    fn regression_opposite_direction_overlap_and_mohring_capacity_guard() {
        let city = build_grid_city(10, 350.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                seed: 11,
                ..Default::default()
            },
        )
        .unwrap();

        // Two corridors covering the EXACT same street in opposite directions (feeder vs diameter half)
        let corr_a = CandidateCorridor {
            id: 0,
            label: "Eastbound".into(),
            role: CorridorRole::Trunk,
            start_xy: MetersXY::new(-1200.0, 0.0),
            end_xy: MetersXY::new(1200.0, 0.0),
            length_m: 2400.0,
            daily_demand_score: 1000.0,
            approx_max_grade_pct: 1.0,
            hub_points: Vec::new(),
        };
        let corr_b = CandidateCorridor {
            id: 1,
            label: "Westbound".into(),
            role: CorridorRole::Feeder,
            start_xy: MetersXY::new(1200.0, 0.0),
            end_xy: MetersXY::new(-1200.0, 0.0),
            length_m: 2400.0,
            daily_demand_score: 900.0,
            approx_max_grade_pct: 1.0,
            hub_points: Vec::new(),
        };
        let cache =
            CorridorRouteCache::build(&city, &demand, &[corr_a, corr_b], &[TransitMode::Bus], None);
        let ov = cache.surface_edge_overlap_ratio(0, TransitMode::Bus, 1, TransitMode::Bus);
        assert!(
            ov > 0.90,
            "opposite-direction routes on the same street must report >0.90 undirected overlap, got {ov:.3}"
        );

        // Mohring capacity guard: a 0.80-loaded Bus at 300s headway with modest daily boardings
        // must NEVER be relaxed to 450s (which would push peak load to 1.20!).
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "B1".into(),
            TransitMode::Bus,
            &[MetersXY::new(-1000.0, 0.0), MetersXY::new(1000.0, 0.0)],
            false,
            false,
            LockState::Proposed,
            None,
        )
        .unwrap();
        let line_id = net.lines[0].id;
        let mut eval = crate::pareto::EvaluatedCandidate {
            network: net,
            fast_metrics: sim_engine::FastEvalMetrics {
                line_ridership: vec![sim_engine::LineRidershipSummary {
                    line_id,
                    name: "B1".into(),
                    mode: "Bus".into(),
                    daily_boardings: 1200,
                    peak_load_factor: 0.80,
                    denied_boardings: 0,
                }],
                ..Default::default()
            },
            economics: econ_model::EconomicsSummary::default(),
            validation: transit_model::ValidationReport::default(),
            is_feasible: true,
            within_budget: true,
            score: 10.0,
        };
        let mut specs = vec![crate::solver::UnlockedLineSpec {
            corridor_idx: 0,
            mode: TransitMode::Bus,
            dedicated_lane: false,
            tsp_enabled: false,
            peak_headway_s: 300,
        }];
        crate::solver::apply_mohring_headways(&city, &mut specs, &[Some(0)], &eval, false);
        assert!(
            specs[0].peak_headway_s <= 318,
            "Mohring headway update must NEVER relax a 0.80-loaded 300s bus into overload (got {}s)",
            specs[0].peak_headway_s
        );

        // The unrounded ceiling is 645.6 s. Nearest rounding would exceed it at 660 s.
        eval.fast_metrics.line_ridership[0].peak_load_factor = 0.395;
        eval.fast_metrics.line_ridership[0].daily_boardings = 10;
        specs[0].peak_headway_s = 300;
        crate::solver::apply_mohring_headways(&city, &mut specs, &[Some(0)], &eval, true);
        assert!(specs[0].peak_headway_s <= 630);
    }

    #[test]
    fn verification_reserves_baseline_budget_boundary_and_all_five_objectives() {
        let config = EconConfig {
            budget_mode: BudgetMode::RealisticBudget {
                max_capex_m: 100.0,
                max_annual_opex_m: 5.0,
            },
            ..Default::default()
        };
        let mut pool: Vec<_> = (0..40)
            .map(|i| {
                let genome = if i == 0 {
                    Vec::new()
                } else {
                    vec![crate::solver::UnlockedLineSpec {
                        corridor_idx: i,
                        mode: TransitMode::Bus,
                        dedicated_lane: false,
                        tsp_enabled: false,
                        peak_headway_s: 300,
                    }]
                };
                (
                    genome,
                    crate::pareto::EvaluatedCandidate {
                        network: TransitNetwork::default(),
                        fast_metrics: sim_engine::FastEvalMetrics {
                            avg_travel_time_min: 20.0,
                            p90_travel_time_min: 40.0,
                            ..Default::default()
                        },
                        economics: econ_model::EconomicsSummary::default(),
                        validation: transit_model::ValidationReport::default(),
                        is_feasible: true,
                        within_budget: true,
                        score: i as f64,
                    },
                )
            })
            .collect();
        pool[1].1.economics.npv_net_cost_m = -1.0;
        pool[2].1.fast_metrics.avg_travel_time_min = 10.0;
        pool[3].1.fast_metrics.transit_share_pct = 30.0;
        pool[4].1.fast_metrics.p90_travel_time_min = 20.0;
        pool[5].1.economics.annual_co2_saved_tons = 20.0;
        for i in 6..10 {
            pool[i].1.within_budget = false;
            pool[i].1.economics.net_annual_subsidy_m = 5.0 + i as f64 / 100.0;
        }
        pool[6].1.economics.capex_total_m = 105.0;
        let selected = crate::solver::select_verification_indices(&pool, &config);
        assert_eq!(selected.len(), 32);
        assert_eq!(
            selected
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            32
        );
        for i in [0, 1, 2, 3, 4, 5, 7, 8, 39] {
            assert!(selected.contains(&i), "missing candidate {i}");
        }
        assert!(!selected.contains(&6) && !selected.contains(&9));
    }

    #[test]
    fn metro_spatial_overlap_allows_cross_and_penalizes_parallel_and_ghost_rail() {
        use core_types::MetersXY;
        let mk_tpl = |pts: Vec<MetersXY>| transit_model::PrecomputedLineTemplate {
            mode: TransitMode::Metro,
            stop_xy: pts,
            stop_nodes: Vec::new(),
            reverse_stop_nodes: Vec::new(),
            forward_edges: Vec::new(),
            reverse_edges: Vec::new(),
            length_m: 4200.0,
            max_grade_pct: 1.0,
            min_curve_radius_m: 300.0,
            geometry_clean: true,
            warning_count: 0,
        };
        // Corridor 0: N-S line through (0, 0)
        let ns = mk_tpl(
            (-2..=2)
                .map(|k| MetersXY::new(0.0, k as f32 * 900.0))
                .collect(),
        );
        // Corridor 1: E-W orthogonal cross through (0, 0) (1 shared hub)
        let ew = mk_tpl(
            (-2..=2)
                .map(|k| MetersXY::new(k as f32 * 900.0, 0.0))
                .collect(),
        );
        // Corridor 2: parallel N-S duplicate offset by 250m
        let ns_dup = mk_tpl(
            (-2..=2)
                .map(|k| MetersXY::new(250.0, k as f32 * 900.0))
                .collect(),
        );
        let cache = crate::corridors::CorridorRouteCache {
            primary_hub_xy: Some(MetersXY::new(0.0, 0.0)),
            city_span_m: 5000.0,
            scc_mask: Vec::new(),
            node_catchment: Vec::new(),
            templates: vec![
                [None, None, None, Some(ns)],
                [None, None, None, Some(ew)],
                [None, None, None, Some(ns_dup)],
            ],
            street_segments: vec![
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            ],
            zone_coverage: vec![Vec::new(); 3],
        };
        let cross_ov =
            cache.surface_edge_overlap_ratio(0, TransitMode::Metro, 1, TransitMode::Metro);
        let dup_ov = cache.surface_edge_overlap_ratio(0, TransitMode::Metro, 2, TransitMode::Metro);
        assert!(
            cross_ov < 0.05,
            "orthogonal Metro cross should have ~0 overlap, got {cross_ov}"
        );
        assert!(
            dup_ov > 0.90,
            "parallel Metro duplicate should have >0.9 overlap, got {dup_ov}"
        );
        // Equal-length symmetry check: two stops near a single hub must NEVER double-match or break symmetry
        let a_sym = mk_tpl(vec![
            MetersXY::new(-500.0, 0.0),
            MetersXY::new(500.0, 0.0),
            MetersXY::new(1500.0, 0.0),
        ]);
        let b_sym = mk_tpl(vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(0.0, 1000.0),
            MetersXY::new(0.0, 2000.0),
        ]);
        let sym_cache = crate::corridors::CorridorRouteCache {
            primary_hub_xy: Some(MetersXY::new(0.0, 0.0)),
            city_span_m: 4000.0,
            scc_mask: Vec::new(),
            node_catchment: Vec::new(),
            templates: vec![
                [None, None, None, Some(a_sym)],
                [None, None, None, Some(b_sym)],
            ],
            street_segments: vec![
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            ],
            zone_coverage: vec![Vec::new(); 2],
        };
        let ab = sym_cache.surface_edge_overlap_ratio(0, TransitMode::Metro, 1, TransitMode::Metro);
        let ba = sym_cache.surface_edge_overlap_ratio(1, TransitMode::Metro, 0, TransitMode::Metro);
        assert_eq!(ab, ba, "Metro overlap must be symmetric: {ab} vs {ba}");
        assert_eq!(
            ab, 0.0,
            "single shared interchange must score 0.0, got {ab}"
        );

        let city = build_grid_city(8, 500.0);
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "M1".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1500.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(1500.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        net.lines[0].service.peak_headway_s = 240;
        let ghost_metrics = sim_engine::FastEvalMetrics {
            total_trips: 1_000_000.0,
            line_ridership: vec![sim_engine::LineRidershipSummary {
                line_id: net.lines[0].id,
                name: "M1".into(),
                mode: "Metro".into(),
                daily_boardings: 250,
                peak_load_factor: 0.01,
                denied_boardings: 0,
            }],
            ..Default::default()
        };
        let ghost_pen = crate::pareto::ghost_rail_penalty(&city, &net, &ghost_metrics);
        assert!(
            ghost_pen > 20.0,
            "ghost Metro with 250 riders must be strongly penalized, got {ghost_pen}"
        );

        let healthy_metrics = sim_engine::FastEvalMetrics {
            total_trips: 1_000_000.0,
            line_ridership: vec![sim_engine::LineRidershipSummary {
                line_id: net.lines[0].id,
                name: "M1".into(),
                mode: "Metro".into(),
                daily_boardings: 25_000,
                peak_load_factor: 0.28,
                denied_boardings: 0,
            }],
            ..Default::default()
        };
        assert_eq!(
            crate::pareto::ghost_rail_penalty(&city, &net, &healthy_metrics),
            0.0
        );

        // Hyper-frequent (4 min = 240s) Metro running at only 8% load must be penalized even with 25k riders
        let empty_fast_metro = sim_engine::FastEvalMetrics {
            total_trips: 1_000_000.0,
            line_ridership: vec![sim_engine::LineRidershipSummary {
                line_id: net.lines[0].id,
                name: "M1".into(),
                mode: "Metro".into(),
                daily_boardings: 25_000,
                peak_load_factor: 0.08,
                denied_boardings: 0,
            }],
            ..Default::default()
        };
        assert!(
            crate::pareto::ghost_rail_penalty(&city, &net, &empty_fast_metro) > 0.0,
            "4-min Metro at 8% peak load must be penalized"
        );

        // Routed Bus with actual stops/edges and 4-min (240s) headway running at 8% load must be penalized
        let mut bus_net = TransitNetwork::default();
        bus_net.add_line_from_waypoints(
            &city,
            "B1".into(),
            TransitMode::Bus,
            &[
                MetersXY::new(-1500.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(1500.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        bus_net.lines[0].service.peak_headway_s = 240;
        let empty_fast_bus = sim_engine::FastEvalMetrics {
            total_trips: 500_000.0,
            line_ridership: vec![sim_engine::LineRidershipSummary {
                line_id: bus_net.lines[0].id,
                name: "B1".into(),
                mode: "Bus".into(),
                daily_boardings: 2_000,
                peak_load_factor: 0.08,
                denied_boardings: 0,
            }],
            ..Default::default()
        };
        assert!(
            crate::pareto::ghost_rail_penalty(&city, &bus_net, &empty_fast_bus) > 0.0,
            "4-min Bus at 8% peak load must be penalized"
        );
    }

    #[test]
    fn optimizer_evaluated_count_covers_polished_feasible_and_prices_dedicated_lane_fleet() {
        let city = build_grid_city(8, 350.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 4,
                seed: 33,
                ..Default::default()
            },
        )
        .unwrap();
        let cfg = OptimizerConfig {
            max_new_lines: 3,
            max_iterations: 8,
            pareto_count: 4,
            seed: 33,
            ..Default::default()
        };
        let res = optimize_transit_network(
            &city,
            &demand,
            &TransitNetwork::default(),
            SimConfig::default(),
            None,
            &cfg,
            None,
            None,
        )
        .unwrap();
        assert!(
            res.feasible_candidates <= res.evaluated_candidates,
            "feasible ({}) must never exceed evaluated ({})",
            res.feasible_candidates,
            res.evaluated_candidates
        );

        // A line with its own lane slows down buses in mixed traffic, if there are enough cars.
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 120_000,
                agent_scale: 4,
                seed: 33,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = sim_engine::FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let mut bus_only = TransitNetwork::default();
        let a = city.graph.node_xy[0];
        let b = city.graph.node_xy[4];
        bus_only
            .add_line_from_waypoints(
                &city,
                "B1".into(),
                TransitMode::Bus,
                &[a, b],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        let mut bus_plus_brt = bus_only.clone();
        bus_plus_brt
            .add_line_from_waypoints(
                &city,
                "BRT1".into(),
                TransitMode::Brt,
                &[a, b],
                true,
                true,
                LockState::Proposed,
                None,
            )
            .unwrap();
        let tt_plain = ctx.period_tt_for_network(&city, &bus_only);
        let tt_ded = ctx.period_tt_for_network(&city, &bus_plus_brt);
        let cyc_plain = bus_only.lines[0].peak_cycle_s(&city, &bus_only.stops, &tt_plain);
        let cyc_ded = bus_plus_brt.lines[0].peak_cycle_s(&city, &bus_plus_brt.stops, &tt_ded);
        assert!(
            cyc_ded > cyc_plain,
            "dedicated BRT sharing a 2-lane street must increase mixed-traffic bus planning cycle: {cyc_plain:.1}s vs {cyc_ded:.1}s"
        );
    }

    #[test]
    fn tndp_column_generation_and_tail_trimming_synthesize_valid_corridors() {
        let city = build_grid_city(10, 450.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 4,
                seed: 2026,
                ..Default::default()
            },
        )
        .unwrap();
        let allowed = vec![TransitMode::Bus, TransitMode::Tram];
        let (mut corridors, hubs) =
            crate::corridors::discover_candidate_corridors_with_flows(&city, &demand, None, 12);
        let orig_len = corridors.len();
        let mut cache = crate::corridors::CorridorRouteCache::build(
            &city,
            &demand,
            &corridors,
            &allowed,
            hubs.first().copied(),
        );

        // 1) Column-generation synthesis from unmet OD pairs preserves existing IDs and routes cleanly
        let fast_ctx =
            sim_engine::FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let (base_m, _) = fast_ctx.evaluate_with_unmet(&city, &TransitNetwork::default());
        assert!(!base_m.top_unmet_od.is_empty());
        let dyn_corrs = crate::corridors::synthesize_dynamic_corridors_from_unmet_od(
            &corridors,
            &demand,
            &hubs,
            &base_m.top_unmet_od,
            cache.city_span_m,
            6,
        );
        if !dyn_corrs.is_empty() {
            let new_ids = cache.append_dynamic_corridors(&city, &demand, &dyn_corrs, &allowed);
            assert_eq!(new_ids[0], orig_len);
            corridors.extend(dyn_corrs);
            assert_eq!(cache.templates.len(), corridors.len());
        }

        // 2) Empty-tail trimming shortens a corridor whose outer segments carry < 8% of peak load
        let base_cid = (0..corridors.len())
            .find(|&cid| {
                cache
                    .get(cid, TransitMode::Bus)
                    .map(|t| t.stop_xy.len() >= 8 && t.length_m >= 2600.0)
                    .unwrap_or(false)
            })
            .expect("need >= 8-stop Bus corridor on 10x10 grid");
        let base_tpl = cache.get(base_cid, TransitMode::Bus).unwrap().clone();
        let n_segs = base_tpl.stop_xy.len() - 1;
        let mut fake_loads = vec![100.0f32; n_segs];
        fake_loads[0] = 2.0; // dead leading tail (< 8%)
        fake_loads[n_segs - 1] = 1.0; // dead trailing tail (< 8%)
        if n_segs >= 8 {
            fake_loads[n_segs - 2] = 3.0;
        }
        let trimmed_cid = cache.trim_corridor_from_segment_loads(
            &city,
            &demand,
            &mut corridors,
            base_cid,
            TransitMode::Bus,
            &fake_loads,
            &allowed,
        );
        assert!(
            trimmed_cid.is_some(),
            "expected dead outer tails (<8%) to synthesize a shorter valid trimmed corridor"
        );
        let t_tpl = cache.get(trimmed_cid.unwrap(), TransitMode::Bus).unwrap();
        assert!(
            t_tpl.length_m < base_tpl.length_m * 0.90,
            "trimmed corridor ({:.0}m) must be significantly shorter than base ({:.0}m)",
            t_tpl.length_m,
            base_tpl.length_m
        );
    }

    #[test]
    fn extract_retained_base_drops_orphan_opt_depots_and_keeps_authored_and_used_depots() {
        let city = build_grid_city(6, 350.0);
        let mut net = TransitNetwork::default();
        let p0 = city.graph.node_xy[0];
        let p1 = city.graph.node_xy[4];
        let p2 = city.graph.node_xy[10];

        // 1) Orphan optimizer-generated depot (is_optimizer_generated=true, unreferenced) -> DROPPED
        let orphan_brt = net.add_depot_raw(
            &city,
            "Brt Opt Depot".into(),
            TransitMode::Brt,
            p0,
            20,
            false,
        );
        net.depots.last_mut().unwrap().is_optimizer_generated = true;

        // 2) Optimizer-generated depot referenced by a locked line -> MUST be kept
        let used_bus = net.add_depot_raw(
            &city,
            "Bus Opt Depot".into(),
            TransitMode::Bus,
            p1,
            30,
            false,
        );
        net.depots.last_mut().unwrap().is_optimizer_generated = true;

        // 3) User-authored depot even if named ending with " Opt Depot" (M1 regression!) -> MUST be kept
        let authored_yard =
            net.add_depot(&city, "North Opt Depot".into(), TransitMode::Bus, p2, 25);

        // 4) Existing baseline depot -> MUST be kept
        let existing_depot = net.add_depot_raw(
            &city,
            "Tram Opt Depot".into(),
            TransitMode::Tram,
            p0,
            15,
            true,
        );
        net.depots.last_mut().unwrap().is_optimizer_generated = true;

        let locked_id = net
            .add_line_from_waypoints(
                &city,
                "B1 Locked".into(),
                TransitMode::Bus,
                &[p0, p1],
                false,
                false,
                LockState::ManualLocked,
                None,
            )
            .unwrap();
        net.lines[locked_id.as_usize()].depot_id = Some(used_bus);

        let retained = crate::solver::extract_retained_base(&net);
        let kept_ids: Vec<_> = retained.depots.iter().map(|d| d.id).collect();
        assert_eq!(
            retained.depots.len(),
            3,
            "only the orphan optimizer depot should be dropped"
        );
        assert!(!kept_ids.contains(&orphan_brt));
        assert!(kept_ids.contains(&used_bus));
        assert!(
            kept_ids.contains(&authored_yard),
            "user depot named 'North Opt Depot' must be kept"
        );
        assert!(kept_ids.contains(&existing_depot));
    }

    #[test]
    fn pareto_prunes_bloated_high_marginal_npv_per_rider_at_urban_scale() {
        use crate::pareto::{select_pareto_alternatives, EvaluatedCandidate};
        use econ_model::EconomicsSummary;
        use transit_model::ValidationReport;

        let mk_cand = |total_trips: f64,
                       npv_m: f64,
                       capex_m: f64,
                       pt_pct: f32,
                       riders: u32,
                       avg_t: f32,
                       p90_t: f32,
                       welfare: f32,
                       daily_cs_usd: f64,
                       co2_t: f64,
                       score: f64| {
            EvaluatedCandidate {
                network: TransitNetwork::default(),
                fast_metrics: sim_engine::FastEvalMetrics {
                    total_trips,
                    transit_share_pct: pt_pct,
                    served_transit_riders: riders,
                    avg_travel_time_min: avg_t,
                    p90_travel_time_min: p90_t,
                    welfare_gain_min: welfare,
                    daily_welfare_gain_usd: daily_cs_usd,
                    ..Default::default()
                },
                economics: EconomicsSummary {
                    horizon_years: 25,
                    discount_rate: 0.04,
                    npv_net_cost_m: npv_m,
                    capex_total_m: capex_m,
                    annual_co2_saved_tons: co2_t,
                    within_budget: true,
                    ..Default::default()
                },
                validation: ValidationReport {
                    is_valid: true,
                    error_count: 0,
                    warning_count: 0,
                    issues: Vec::new(),
                },
                is_feasible: true,
                within_budget: true,
                score,
            }
        };

        // 1) Bloated ghost-Metro candidate ($460k/rider, MBCR ~0.05) pruned; good upgrade kept
        let surface = mk_cand(
            450_000.0, 300.0, 220.0, 25.5, 115_000, 14.1, 22.8, 0.90, 232_000.0, 20_000.0, 50.0,
        );
        let strong_upgrade = mk_cand(
            450_000.0, 500.0, 400.0, 27.8, 125_000, 13.8, 22.2, 1.15, 297_000.0, 22_000.0, 55.0,
        );
        let bloated_metro = mk_cand(
            450_000.0, 2_800.0, 2_100.0, 28.9, 130_000, 13.7, 22.0, 1.25, 323_000.0, 22_500.0, 20.0,
        );
        let front = select_pareto_alternatives(vec![surface, strong_upgrade, bloated_metro], 4);
        assert_eq!(
            front.len(),
            2,
            "bloated $460k/rider candidate must be pruned"
        );
        assert!(front.iter().all(|a| a.economics.npv_net_cost_m < 1_000.0));

        // 2) Incremental BCR ladder regression (Astra H4 / Opus M1): a tiny negative-NPV anchor A
        //    must NEVER prune a high-value network C that is a strong incremental step over B!
        let a = mk_cand(
            100_000.0, -20.0, 10.0, 10.0, 10_000, 20.0, 40.0, 0.00, 0.0, 1_000.0, 30.0,
        );
        let b = mk_cand(
            100_000.0, 350.0, 300.0, 18.0, 18_000, 19.8, 38.0, 0.15, 8_600.0, 1_500.0, 40.0,
        );
        let c = mk_cand(
            100_000.0, 530.0, 460.0, 25.0, 25_000, 19.3, 35.0, 0.50, 28_750.0, 2_500.0, 60.0,
        );
        let ladder = select_pareto_alternatives(vec![a, b, c], 4);
        assert_eq!(
            ladder.len(),
            3,
            "high-value C (best score & strong incremental step over B) must survive alongside A and B"
        );
        assert!(
            ladder
                .iter()
                .any(|x| (x.economics.npv_net_cost_m - 530.0).abs() < 1.0),
            "C must remain on the Pareto front"
        );
    }
}
