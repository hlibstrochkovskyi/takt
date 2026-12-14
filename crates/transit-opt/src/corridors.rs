use core_types::geo::point_in_polygon;
use core_types::{CityWorld, MetersXY};
use demand_gen::DemandModel;
use transit_model::{estimate_depot_land_multiplier, TransitMode};

/// Structural network role of a discovered candidate corridor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorridorRole {
    /// Major high-volume radial/diametral backbone (indices 0..6 are RL-stable).
    Trunk,
    /// Outer residential neighborhood connected directly into a major interchange hub.
    Feeder,
    /// Tangential orbital/crosstown link bypassing the central core.
    Ring,
}

/// High-demand geographic corridor discovered from H3 desire lines & activity hubs.
#[derive(Debug, Clone)]
pub struct CandidateCorridor {
    pub id: usize,
    pub label: String,
    pub role: CorridorRole,
    pub start_xy: MetersXY,
    pub end_xy: MetersXY,
    pub length_m: f32,
    pub daily_demand_score: f32,
    /// Estimated maximum surface terrain grade (%) along the corridor (used to avoid steep tram proposals).
    pub approx_max_grade_pct: f32,
    /// Ordered hub waypoints along the corridor (densest H3 zones projected onto the axis).
    pub hub_points: Vec<MetersXY>,
}

impl CandidateCorridor {
    /// Generates clean mode-appropriate station waypoints along this corridor:
    /// - Metro: gentle straight/smooth spine with 700–1100m spacing (avoids sharp <250m curves!)
    /// - Tram / BRT: 450–650m spacing following demand hubs
    /// - Bus: 380–550m spacing
    pub fn build_waypoints_for_mode(&self, mode: TransitMode) -> Vec<MetersXY> {
        let target_spacing_m = match mode {
            TransitMode::Metro => 850.0f32,
            TransitMode::Brt => 600.0f32,
            TransitMode::Tram => 520.0f32,
            TransitMode::Bus => 450.0f32,
        };

        // For Metro, strictly use linear/gently-bent axis waypoints so horizontal curve radius stays >= 250m!
        if mode == TransitMode::Metro {
            let n_segs = ((self.length_m / target_spacing_m).round() as usize).clamp(2, 10);
            return (0..=n_segs)
                .map(|k| {
                    let t = (k as f32) / (n_segs as f32);
                    MetersXY::new(
                        self.start_xy.x + t * (self.end_xy.x - self.start_xy.x),
                        self.start_xy.y + t * (self.end_xy.y - self.start_xy.y),
                    )
                })
                .collect();
        }

        // For surface modes, snap through intermediate H3 demand hubs while enforcing clean spacing
        let mut pts = Vec::new();
        pts.push(self.start_xy);
        for &hp in &self.hub_points {
            let last = *pts.last().unwrap();
            if last.distance_to(hp) >= target_spacing_m * 0.72
                && hp.distance_to(self.end_xy) >= target_spacing_m * 0.60
            {
                pts.push(hp);
            }
        }
        if pts.last().unwrap().distance_to(self.end_xy) >= target_spacing_m * 0.45 {
            pts.push(self.end_xy);
        }

        // Subdivide any long gap > 1.6 * target_spacing_m
        let mut refined = Vec::new();
        for w in pts.windows(2) {
            refined.push(w[0]);
            let d = w[0].distance_to(w[1]);
            if d > target_spacing_m * 1.6 {
                let extra = ((d / target_spacing_m).round() as usize).max(2);
                for k in 1..extra {
                    let t = (k as f32) / (extra as f32);
                    refined.push(MetersXY::new(
                        w[0].x + t * (w[1].x - w[0].x),
                        w[0].y + t * (w[1].y - w[0].y),
                    ));
                }
            }
        }
        if let Some(&last) = pts.last() {
            refined.push(last);
        }
        refined
    }
}

fn is_in_water(world: &CityWorld, xy: MetersXY) -> bool {
    world.water_bodies.iter().any(|wb| {
        xy.x >= wb.bbox_min.x
            && xy.x <= wb.bbox_max.x
            && xy.y >= wb.bbox_min.y
            && xy.y <= wb.bbox_max.y
            && point_in_polygon(xy, &wb.outer_ring)
    })
}

fn estimate_corridor_grade(world: &CityWorld, a: MetersXY, b: MetersXY) -> f32 {
    let dist = a.distance_to(b).max(1.0);
    let steps = ((dist / 80.0).ceil() as usize).clamp(2, 60);
    let mut max_g = 0.0f32;
    let mut prev_z = world.dem.sample(a);
    let ds = dist / (steps as f32);
    for k in 1..=steps {
        let t = (k as f32) / (steps as f32);
        let p = MetersXY::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y));
        let z = world.dem.sample(p);
        let g = ((z - prev_z).abs() / ds) * 100.0;
        if g > max_g {
            max_g = g;
        }
        prev_z = z;
    }
    max_g
}

/// Discovers ranked, spatially diverse high-demand corridors from H3 desire lines & zone activities.
pub fn discover_candidate_corridors(
    world: &CityWorld,
    demand: &DemandModel,
    max_corridors: usize,
) -> Vec<CandidateCorridor> {
    let zones = &demand.patterns.zones;
    let desires = &demand.patterns.top_desire_lines;

    // Compute city spatial span so compact historic centers (~1.5 km) discover diverse multi-modal
    // corridors instead of collapsing everything under large-city 900m/550m thresholds!
    let mut city_span = 2400.0f32;
    if zones.len() >= 2 {
        let mut gx0 = f32::INFINITY;
        let mut gx1 = f32::NEG_INFINITY;
        let mut gy0 = f32::INFINITY;
        let mut gy1 = f32::NEG_INFINITY;
        for z in zones {
            gx0 = gx0.min(z.center_xy.x);
            gx1 = gx1.max(z.center_xy.x);
            gy0 = gy0.min(z.center_xy.y);
            gy1 = gy1.max(z.center_xy.y);
        }
        city_span = (gx1 - gx0).max(gy1 - gy0).max(800.0);
    }
    // Scale trunk/feeder floors smoothly with city span while preserving `feeder_min_len < min_corridor_len`
    // and never starving compact <1km synthetic test grids.
    let min_corridor_len = (city_span * 0.28).clamp(400.0, 1150.0).min(city_span * 0.45);
    let dedup_radius = (city_span * 0.16).clamp(220.0, 550.0);

    let mut raw: Vec<(MetersXY, MetersXY, f32)> = Vec::new();

    // 1. Seed from top H3 desire lines (longest high-volume flows)
    for dl in desires.iter().take(60) {
        if dl.distance_m >= min_corridor_len && dl.daily_trips > 0 {
            // Weight strongly by passenger-km potential
            let score = (dl.daily_trips as f32) * (dl.distance_m / 1000.0).clamp(0.8, 6.0);
            raw.push((dl.from_xy, dl.to_xy, score));
        }
    }

    // 2. Also add major radial/diametral axes across top activity zones (ensures citywide coverage
    // even on symmetric synthetic grids where individual desire lines are short!)
    if zones.len() >= 4 {
        let mut by_activity: Vec<usize> = (0..zones.len()).collect();
        by_activity.sort_by(|&a, &b| {
            let act_a = zones[a].residents + zones[a].jobs;
            let act_b = zones[b].residents + zones[b].jobs;
            act_b.cmp(&act_a)
        });
        let top_k = by_activity.len().min(16);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &zi in &by_activity[..top_k] {
            let p = zones[zi].center_xy;
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        let cx = 0.5 * (min_x + max_x);
        let cy = 0.5 * (min_y + max_y);
        let span_x = (max_x - min_x).max(min_corridor_len * 1.2);
        let span_y = (max_y - min_y).max(min_corridor_len * 1.2);

        // 4 canonical diametral axes (E-W, N-S, NE-SW, NW-SE) + 2 orbital/crosstown chords
        let synth_axes = [
            (
                MetersXY::new(min_x + 0.08 * span_x, cy),
                MetersXY::new(max_x - 0.08 * span_x, cy),
                1.15f32,
            ),
            (
                MetersXY::new(cx, min_y + 0.08 * span_y),
                MetersXY::new(cx, max_y - 0.08 * span_y),
                1.10f32,
            ),
            (
                MetersXY::new(min_x + 0.12 * span_x, min_y + 0.12 * span_y),
                MetersXY::new(max_x - 0.12 * span_x, max_y - 0.12 * span_y),
                0.95f32,
            ),
            (
                MetersXY::new(min_x + 0.12 * span_x, max_y - 0.12 * span_y),
                MetersXY::new(max_x - 0.12 * span_x, min_y + 0.12 * span_y),
                0.90f32,
            ),
            (
                MetersXY::new(min_x + 0.10 * span_x, cy + 0.28 * span_y),
                MetersXY::new(max_x - 0.10 * span_x, cy + 0.28 * span_y),
                0.80f32,
            ),
            (
                MetersXY::new(min_x + 0.10 * span_x, cy - 0.28 * span_y),
                MetersXY::new(max_x - 0.10 * span_x, cy - 0.28 * span_y),
                0.78f32,
            ),
        ];

        let base_score = raw
            .iter()
            .map(|r| r.2)
            .fold(0.0f32, f32::max)
            .max(500.0);
        for (a, b, mult) in synth_axes {
            if a.distance_to(b) >= min_corridor_len {
                // Keep synthetic axes below strongest real desire corridors so real demand leads
                raw.push((a, b, base_score * (mult * 0.65)));
            }
        }
    }

    raw.sort_by(|a, b| b.2.total_cmp(&a.2));

    // 3. Deduplicate nearly overlapping corridors and project nearby H3 hubs onto each axis.
    // Reserve slots above 10 for hierarchical Feeder & Ring corridors while keeping `0..6` strictly stable for RL!
    let trunk_limit = if max_corridors > 10 {
        max_corridors - 6
    } else {
        max_corridors
    };
    let mut selected: Vec<CandidateCorridor> = Vec::new();
    for (a, b, score) in raw {
        if selected.len() >= trunk_limit {
            break;
        }
        let len = a.distance_to(b);
        if len < min_corridor_len {
            continue;
        }

        // Check spatial diversity against already-selected corridors (avoid duplicate parallel axes)
        let dup = selected.iter().any(|c| {
            let same_dir =
                c.start_xy.distance_to(a) < dedup_radius && c.end_xy.distance_to(b) < dedup_radius;
            let rev_dir =
                c.start_xy.distance_to(b) < dedup_radius && c.end_xy.distance_to(a) < dedup_radius;
            same_dir || rev_dir
        });
        if dup {
            continue;
        }

        // Collect H3 activity hubs within 420m laterally of the axis, ordered along `t in (0.12..0.88)`
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len2 = (dx * dx + dy * dy).max(1.0);
        let mut hubs: Vec<(f32, f32, MetersXY)> = Vec::new();
        for z in zones {
            let t = ((z.center_xy.x - a.x) * dx + (z.center_xy.y - a.y) * dy) / len2;
            if !(0.12..=0.88).contains(&t) {
                continue;
            }
            let proj = MetersXY::new(a.x + t * dx, a.y + t * dy);
            let lat_d = proj.distance_to(z.center_xy);
            if lat_d <= 420.0 && !is_in_water(world, z.center_xy) {
                hubs.push((t, (z.residents + z.jobs) as f32, z.center_xy));
            }
        }
        hubs.sort_by(|u, v| u.0.total_cmp(&v.0));

        // Bin along axis (~400m bins) and pick the STRONGEST activity hub in each bin!
        let mut hub_points = Vec::new();
        let mut cur_bin: Option<(f32, f32, MetersXY)> = None;
        for (t, act, xy) in hubs {
            match cur_bin {
                None => cur_bin = Some((t, act, xy)),
                Some((bt, bact, bxy)) => {
                    if (t - bt) * len < 400.0 {
                        if act > bact {
                            cur_bin = Some((t, act, xy));
                        }
                    } else {
                        hub_points.push(bxy);
                        cur_bin = Some((t, act, xy));
                    }
                }
            }
        }
        if let Some((_, _, bxy)) = cur_bin {
            hub_points.push(bxy);
        }

        let grade = estimate_corridor_grade(world, a, b);
        let id = selected.len();
        selected.push(CandidateCorridor {
            id,
            label: format!("Trunk {}", id + 1),
            role: CorridorRole::Trunk,
            start_xy: a,
            end_xy: b,
            length_m: len,
            daily_demand_score: score,
            approx_max_grade_pct: grade,
            hub_points,
        });
    }

    // Safety fallback for compact fixtures: if strict length floor filtered out every corridor,
    // retain the strongest non-trivial desire line so optimization never fails with `NoCorridors`.
    if selected.is_empty() {
        if let Some(dl) = desires.iter().find(|d| d.distance_m >= 150.0 && d.daily_trips > 0) {
            selected.push(CandidateCorridor {
                id: 0,
                label: "Trunk 1".into(),
                role: CorridorRole::Trunk,
                start_xy: dl.from_xy,
                end_xy: dl.to_xy,
                length_m: dl.distance_m,
                daily_demand_score: dl.daily_trips as f32,
                approx_max_grade_pct: estimate_corridor_grade(world, dl.from_xy, dl.to_xy),
                hub_points: Vec::new(),
            });
        }
    }

    // 4. Hierarchical Network Synthesis (indices >= trunk_limit):
    //    (a) Hub-Snapped Feeders: connect underserved outer residential zones directly to major interchange hubs
    //    (b) Ring / Orbital Chords: connect outer high-activity districts tangentially around the core
    if selected.len() < max_corridors && zones.len() >= 6 {
        let mut by_jobs: Vec<usize> = (0..zones.len()).collect();
        by_jobs.sort_by(|&a, &b| {
            let sa = zones[a].jobs * 2 + zones[a].residents;
            let sb = zones[b].jobs * 2 + zones[b].residents;
            sb.cmp(&sa)
        });
        let mut major_hubs: Vec<MetersXY> = Vec::new();
        for &zi in &by_jobs {
            let p = zones[zi].center_xy;
            if is_in_water(world, p) {
                continue;
            }
            if major_hubs.iter().all(|h| h.distance_to(p) >= 550.0) {
                major_hubs.push(p);
                if major_hubs.len() >= 4 {
                    break;
                }
            }
        }
        // Also snap hub anchors to the actual midpoint/hub stations of the top 2 Trunk corridors
        for c in selected.iter().take(2) {
            if let Some(&hp) = c.hub_points.get(c.hub_points.len() / 2) {
                if major_hubs.iter().all(|h| h.distance_to(hp) >= 400.0) {
                    major_hubs.push(hp);
                }
            }
        }

        if !major_hubs.is_empty() {
            let feeder_min_len = (min_corridor_len * 0.78)
                .clamp(350.0, 920.0)
                .min(city_span * 0.48);
            let mut by_res: Vec<usize> = (0..zones.len()).collect();
            by_res.sort_by(|&a, &b| zones[b].residents.cmp(&zones[a].residents));

            let mut added_feeders = 0usize;
            for &zi in &by_res {
                if selected.len() >= max_corridors || added_feeders >= 4 {
                    break;
                }
                let z = &zones[zi];
                if z.residents < 80 || is_in_water(world, z.center_xy) {
                    continue;
                }
                let Some(&hub) = major_hubs
                    .iter()
                    .min_by(|a, b| a.distance_to(z.center_xy).total_cmp(&b.distance_to(z.center_xy)))
                else {
                    continue;
                };
                let len = z.center_xy.distance_to(hub);
                if len < feeder_min_len || len > city_span * 0.65 {
                    continue;
                }
                let dup = selected.iter().any(|c| {
                    let same = c.start_xy.distance_to(z.center_xy) < dedup_radius * 0.85
                        && c.end_xy.distance_to(hub) < dedup_radius * 0.85;
                    let rev = c.start_xy.distance_to(hub) < dedup_radius * 0.85
                        && c.end_xy.distance_to(z.center_xy) < dedup_radius * 0.85;
                    same || rev
                });
                if dup {
                    continue;
                }
                let grade = estimate_corridor_grade(world, z.center_xy, hub);
                let id = selected.len();
                selected.push(CandidateCorridor {
                    id,
                    label: format!("Feeder {}", added_feeders + 1),
                    role: CorridorRole::Feeder,
                    start_xy: z.center_xy,
                    end_xy: hub,
                    length_m: len,
                    daily_demand_score: (z.residents as f32) * 1.4,
                    approx_max_grade_pct: grade,
                    hub_points: Vec::new(),
                });
                added_feeders += 1;
            }

            // (b) Synthesize up to 2 Ring/Chord links connecting outer districts around the city core
            let core = major_hubs[0];
            let mut outer_pts: Vec<(f32, f32, MetersXY)> = zones
                .iter()
                .filter(|z| !is_in_water(world, z.center_xy))
                .filter_map(|z| {
                    let d = z.center_xy.distance_to(core);
                    if d >= city_span * 0.22 && d <= city_span * 0.48 {
                        let ang = (z.center_xy.y - core.y).atan2(z.center_xy.x - core.x);
                        Some((ang, (z.residents + z.jobs) as f32, z.center_xy))
                    } else {
                        None
                    }
                })
                .collect();
            outer_pts.sort_by(|a, b| b.1.total_cmp(&a.1));
            // Pick up to 4 angularly well-separated outer anchors
            let mut ring_anchors: Vec<(f32, MetersXY)> = Vec::new();
            for (ang, _, xy) in outer_pts {
                if ring_anchors.iter().all(|(a2, _)| {
                    let mut da = (ang - a2).abs();
                    if da > std::f32::consts::PI {
                        da = std::f32::consts::TAU - da;
                    }
                    da >= 1.1
                }) {
                    ring_anchors.push((ang, xy));
                    if ring_anchors.len() >= 4 {
                        break;
                    }
                }
            }
            ring_anchors.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut added_rings = 0usize;
            for pair in ring_anchors.windows(2) {
                if selected.len() >= max_corridors || added_rings >= 2 {
                    break;
                }
                let a = pair[0].1;
                let b = pair[1].1;
                let len = a.distance_to(b);
                if len < min_corridor_len {
                    continue;
                }
                let dup = selected.iter().any(|c| {
                    (c.start_xy.distance_to(a) < dedup_radius && c.end_xy.distance_to(b) < dedup_radius)
                        || (c.start_xy.distance_to(b) < dedup_radius && c.end_xy.distance_to(a) < dedup_radius)
                });
                if dup {
                    continue;
                }
                let grade = estimate_corridor_grade(world, a, b);
                let id = selected.len();
                selected.push(CandidateCorridor {
                    id,
                    label: format!("Ring {}", added_rings + 1),
                    role: CorridorRole::Ring,
                    start_xy: a,
                    end_xy: b,
                    length_m: len,
                    daily_demand_score: 400.0,
                    approx_max_grade_pct: grade,
                    hub_points: Vec::new(),
                });
                added_rings += 1;
            }
        }
    }

    selected
}

/// Precomputes ranked dry, low-land-cost peripheral depot candidate sites ONCE per optimization run
/// (avoids O(Z * B) building scans inside candidate materialization!).
pub fn precompute_depot_sites(world: &CityWorld, demand: &DemandModel) -> Vec<(f32, MetersXY)> {
    let mut candidates: Vec<(f32, MetersXY)> = Vec::new();
    for z in &demand.patterns.zones {
        if is_in_water(world, z.center_xy) {
            continue;
        }
        let mult = estimate_depot_land_multiplier(world, z.center_xy);
        candidates.push((mult, z.center_xy));
    }
    if candidates.is_empty() {
        let n = world.graph.num_nodes();
        for u in (0..n).step_by((n / 32).max(1)) {
            let xy = world.graph.node_xy[u];
            if !is_in_water(world, xy) {
                let mult = estimate_depot_land_multiplier(world, xy);
                candidates.push((mult, xy));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    candidates.truncate(16);
    candidates
}

/// Picks the best precomputed dry depot site balancing low land cost + proximity to `anchor_xy`.
pub fn pick_depot_site_near(
    sites: &[(f32, MetersXY)],
    anchor_xy: MetersXY,
    slot_idx: usize,
) -> MetersXY {
    if sites.is_empty() {
        return MetersXY::new(0.0, 0.0);
    }
    let mut scored: Vec<(f32, MetersXY)> = sites
        .iter()
        .map(|&(land, xy)| {
            let dist_km = xy.distance_to(anchor_xy) / 1000.0;
            (land + dist_km * 0.14, xy)
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    scored[slot_idx % scored.len().min(4)].1
}

/// Finds a dry, low-land-cost peripheral depot site in `world` (convenience wrapper).
pub fn find_best_depot_site(world: &CityWorld, demand: &DemandModel, slot_idx: usize) -> MetersXY {
    let sites = precompute_depot_sites(world, demand);
    pick_depot_site_near(&sites, MetersXY::new(0.0, 0.0), slot_idx)
}
