use core_types::geo::point_in_polygon;
use core_types::{CityWorld, MetersXY, RoadClass};
use demand_gen::DemandModel;
use rayon::prelude::*;
use std::collections::HashMap;
use transit_model::{
    compute_surface_scc_mask, estimate_depot_land_multiplier, precompute_auto_spaced_line,
    PrecomputedLineTemplate, TransitMode,
};

/// Structural network role of a discovered candidate corridor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorridorRole {
    /// Major high-volume radial/diametral backbone through central hubs (indices 0..6 are RL-stable).
    Trunk,
    /// Outer residential neighborhood connected directly into a major interchange hub (Bus-only).
    Feeder,
    /// Tangential orbital/crosstown link bypassing the central core.
    Ring,
}

/// High-demand geographic corridor discovered from urban arterial flow, gravity hubs, & H3 demand.
#[derive(Debug, Clone)]
pub struct CandidateCorridor {
    pub id: usize,
    pub label: String,
    pub role: CorridorRole,
    pub start_xy: MetersXY,
    pub end_xy: MetersXY,
    pub length_m: f32,
    pub daily_demand_score: f32,
    /// Estimated maximum surface terrain grade (%) along the corridor (refined by pre-routed cache).
    pub approx_max_grade_pct: f32,
    /// Clean ordered anchor waypoints (`[start, ...hubs, end]`, typically 2–3 points, zero zig-zags).
    pub hub_points: Vec<MetersXY>,
}

impl CandidateCorridor {
    /// Clean 2–4 anchor sequence `[start, ...intermediate_hubs, end]` used by boulevard auto-spacing.
    pub fn anchors(&self) -> Vec<MetersXY> {
        let mut pts = Vec::with_capacity(self.hub_points.len() + 2);
        pts.push(self.start_xy);
        for &hp in &self.hub_points {
            if pts
                .last()
                .map(|p| p.distance_to(hp) >= 220.0)
                .unwrap_or(true)
                && hp.distance_to(self.end_xy) >= 220.0
            {
                pts.push(hp);
            }
        }
        if pts
            .last()
            .map(|p| p.distance_to(self.end_xy) >= 150.0)
            .unwrap_or(true)
        {
            pts.push(self.end_xy);
        }
        pts
    }

    /// Generates clean mode-appropriate station waypoints along this corridor (used by RL env & fallback).
    pub fn build_waypoints_for_mode(&self, mode: TransitMode) -> Vec<MetersXY> {
        let target_spacing_m = match mode {
            TransitMode::Metro => 850.0f32,
            TransitMode::Brt => 520.0f32,
            TransitMode::Tram => 430.0f32,
            TransitMode::Bus => 360.0f32,
        };
        let anchors = self.anchors();
        let mut out = Vec::new();
        for (seg_idx, w) in anchors.windows(2).enumerate() {
            if seg_idx == 0 {
                out.push(w[0]);
            }
            let d = w[0].distance_to(w[1]);
            let n_segs = ((d / target_spacing_m).round() as usize).clamp(1, 12);
            for k in 1..=n_segs {
                let t = (k as f32) / (n_segs as f32);
                let pt = MetersXY::new(
                    w[0].x + t * (w[1].x - w[0].x),
                    w[0].y + t * (w[1].y - w[0].y),
                );
                if out
                    .last()
                    .map(|p| p.distance_to(pt) >= target_spacing_m * 0.45)
                    .unwrap_or(true)
                {
                    out.push(pt);
                }
            }
        }
        if out.len() < 2 {
            vec![self.start_xy, self.end_xy]
        } else {
            out
        }
    }
}

/// Pre-routed, engineering-checked geometry cache for ALL `(corridor_idx, TransitMode)` pairs!
/// Built ONCE in parallel via Rayon before ALNS (~100–250ms), eliminating ALL A* and SCC work
/// inside the optimization loop (1,000x faster candidate materialization!).
#[derive(Debug, Clone)]
pub struct CorridorRouteCache {
    pub primary_hub_xy: Option<MetersXY>,
    pub city_span_m: f32,
    /// Retained surface SCC mask so mid-ALNS dynamic column generation & tail trimming run in O(1) setup!
    pub scc_mask: Vec<bool>,
    /// Retained node catchment score array for dynamic boulevard stop placement.
    pub node_catchment: Vec<f32>,
    /// `templates[corridor_idx][mode as usize]`
    pub templates: Vec<[Option<PrecomputedLineTemplate>; 4]>,
    /// Sorted unique undirected street segments `((u_min, v_max), length_m)` built from
    /// `forward_edges ∪ reverse_edges` for direction- and segmentation-invariant overlap calculation.
    pub street_segments: Vec<[Vec<((u32, u32), f32)>; 4]>,
    /// H3 zone indices within 520m of each corridor's stops (for instant O(1) demand-guided repair!).
    pub zone_coverage: Vec<Vec<u16>>,
}

fn build_corridor_cache_entry(
    world: &CityWorld,
    zones: &[demand_gen::H3ZoneSummary],
    city_span_m: f32,
    scc_mask: &[bool],
    node_catchment: &[f32],
    corr: &CandidateCorridor,
    allowed_modes: &[TransitMode],
) -> (
    [Option<PrecomputedLineTemplate>; 4],
    [Vec<((u32, u32), f32)>; 4],
    Vec<u16>,
) {
    let anchors = corr.anchors();
    let mut tpls: [Option<PrecomputedLineTemplate>; 4] = Default::default();
    let mut seg_sets: [Vec<((u32, u32), f32)>; 4] = Default::default();
    let g = &world.graph;

    for &mode in &[
        TransitMode::Bus,
        TransitMode::Brt,
        TransitMode::Tram,
        TransitMode::Metro,
    ] {
        if !allowed_modes.contains(&mode) {
            continue;
        }
        if !corridor_role_allows_mode(corr.role, mode) {
            continue;
        }
        let Some(tpl) = precompute_auto_spaced_line(
            world,
            mode,
            &anchors,
            Some(scc_mask),
            Some(node_catchment),
        ) else {
            continue;
        };
        if !length_valid_for_mode(tpl.length_m, mode, city_span_m) {
            continue;
        }
        if matches!(
            mode,
            TransitMode::Brt | TransitMode::Tram | TransitMode::Metro
        ) && !tpl.geometry_clean
        {
            continue;
        }
        let mut segments: Vec<_> = tpl
            .forward_edges
            .iter()
            .chain(&tpl.reverse_edges)
            .map(|edge| {
                let i = edge.as_usize();
                let a = g.edge_sources[i].0;
                let b = g.edge_targets[i].0;
                ((a.min(b), a.max(b)), g.edge_length_m[i])
            })
            .collect();
        segments.sort_unstable_by_key(|s| s.0);
        segments.dedup_by_key(|s| s.0);
        seg_sets[mode as usize] = segments;
        tpls[mode as usize] = Some(tpl);
    }

    let rep_stops: Option<&[MetersXY]> = tpls[TransitMode::Bus as usize]
        .as_ref()
        .or_else(|| tpls[TransitMode::Tram as usize].as_ref())
        .or_else(|| tpls[TransitMode::Brt as usize].as_ref())
        .or_else(|| tpls[TransitMode::Metro as usize].as_ref())
        .map(|t| t.stop_xy.as_slice());

    let mut cov_zones: Vec<u16> = Vec::new();
    if let Some(stops) = rep_stops {
        let r2 = 520.0f32 * 520.0f32;
        for (zi, z) in zones.iter().enumerate() {
            if stops.iter().any(|s| s.distance_sq(z.center_xy) <= r2) {
                cov_zones.push(zi as u16);
            }
        }
    }

    (tpls, seg_sets, cov_zones)
}

#[inline]
fn point_to_segment_dist(p: MetersXY, a: MetersXY, b: MetersXY) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-6 {
        return p.distance_to(a);
    }
    let t = (((p.x - a.x) * abx + (p.y - a.y) * aby) / len2).clamp(0.0, 1.0);
    let proj = MetersXY::new(a.x + t * abx, a.y + t * aby);
    p.distance_to(proj)
}

/// Graph-level Column-Generation Pricing Subproblem: synthesizes fresh high-demand corridors
/// (diametral spines, CBD-bypassing orbital chords, and hub feeders) directly from residual
/// unmet car OD pairs discovered mid-optimization!
pub fn synthesize_dynamic_corridors_from_unmet_od(
    existing_corridors: &[CandidateCorridor],
    demand: &DemandModel,
    hubs: &[MetersXY],
    top_unmet_od: &[(u16, u16, f32)],
    city_span_m: f32,
    max_new: usize,
) -> Vec<CandidateCorridor> {
    if max_new == 0 || top_unmet_od.is_empty() {
        return Vec::new();
    }
    let zones = &demand.patterns.zones;
    let primary_hub = hubs.first().copied();
    let min_trunk_m = (city_span_m * 0.22).clamp(1800.0, 3200.0);
    let min_feeder_m = (city_span_m * 0.14).clamp(1300.0, 2200.0);
    let dup_r = 750.0f32;

    let mut out: Vec<CandidateCorridor> = Vec::with_capacity(max_new);
    let is_duplicate = |s: MetersXY, e: MetersXY, out_list: &[CandidateCorridor]| -> bool {
        existing_corridors.iter().chain(out_list.iter()).any(|c| {
            (c.start_xy.distance_to(s) < dup_r && c.end_xy.distance_to(e) < dup_r)
                || (c.start_xy.distance_to(e) < dup_r && c.end_xy.distance_to(s) < dup_r)
        })
    };

    for &(oz, dz, unmet_trips) in top_unmet_od {
        if out.len() >= max_new {
            break;
        }
        let (Some(za), Some(zb)) = (zones.get(oz as usize), zones.get(dz as usize)) else {
            continue;
        };
        let mut s = za.center_xy;
        let mut e = zb.center_xy;
        let mut dist = s.distance_to(e);
        let mut role = CorridorRole::Ring;
        let mut hub_points = Vec::new();

        if dist < min_trunk_m {
            // Short unmet OD: synthesize a feeder connecting the outer end into the primary hub.
            let Some(hub) = primary_hub else {
                continue;
            };
            let outer = if s.distance_to(hub) >= e.distance_to(hub) {
                s
            } else {
                e
            };
            let fd = outer.distance_to(hub);
            if fd < min_feeder_m {
                continue;
            }
            s = outer;
            e = hub;
            dist = fd;
            role = CorridorRole::Feeder;
        } else if let Some(hub) = primary_hub {
            let hub_d = point_to_segment_dist(hub, s, e);
            let detour = (s.distance_to(hub) + hub.distance_to(e)) / dist.max(1.0);
            if hub_d <= 1500.0
                && detour <= 1.28
                && s.distance_to(hub) >= 700.0
                && e.distance_to(hub) >= 700.0
            {
                role = CorridorRole::Trunk;
                hub_points.push(hub);
            } else {
                // Check secondary hubs along the orbital chord for natural interchange anchoring
                if let Some(&mid_hub) = hubs.iter().skip(1).find(|&&h| {
                    point_to_segment_dist(h, s, e) <= 900.0
                        && (s.distance_to(h) + h.distance_to(e)) <= dist * 1.22
                        && s.distance_to(h) >= 700.0
                        && e.distance_to(h) >= 700.0
                }) {
                    hub_points.push(mid_hub);
                }
                role = CorridorRole::Ring;
            }
        }

        if is_duplicate(s, e, &out) {
            continue;
        }
        let next_id = existing_corridors.len() + out.len();
        let role_tag = match role {
            CorridorRole::Trunk => "CG Spine",
            CorridorRole::Ring => "CG Orbital",
            CorridorRole::Feeder => "CG Feeder",
        };
        out.push(CandidateCorridor {
            id: next_id,
            label: format!("{role_tag} {}", out.len() + 1),
            role,
            start_xy: s,
            end_xy: e,
            length_m: dist,
            daily_demand_score: (unmet_trips * 4.0).max(1.0),
            approx_max_grade_pct: 4.5,
            hub_points,
        });
    }
    out
}

impl CorridorRouteCache {
    /// Builds the full pre-routed corridor cache in parallel across all CPU cores.
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        corridors: &[CandidateCorridor],
        allowed_modes: &[TransitMode],
        primary_hub_xy: Option<MetersXY>,
    ) -> Self {
        let zones = &demand.patterns.zones;
        let city_span_m = compute_city_span(zones);
        let scc_mask = compute_surface_scc_mask(world);
        let node_catchment = build_node_catchment_scores(world, demand);

        // Pre-route every (corridor, allowed_mode) in parallel via Rayon!
        let per_corr: Vec<(
            [Option<PrecomputedLineTemplate>; 4],
            [Vec<((u32, u32), f32)>; 4],
            Vec<u16>,
        )> = corridors
            .par_iter()
            .map(|corr| {
                build_corridor_cache_entry(
                    world,
                    zones,
                    city_span_m,
                    &scc_mask,
                    &node_catchment,
                    corr,
                    allowed_modes,
                )
            })
            .collect();

        let mut templates = Vec::with_capacity(per_corr.len());
        let mut street_segments = Vec::with_capacity(per_corr.len());
        let mut zone_coverage = Vec::with_capacity(per_corr.len());
        for (t, s, z) in per_corr {
            templates.push(t);
            street_segments.push(s);
            zone_coverage.push(z);
        }

        Self {
            primary_hub_xy,
            city_span_m,
            scc_mask,
            node_catchment,
            templates,
            street_segments,
            zone_coverage,
        }
    }

    /// Pre-routes dynamically synthesized corridors mid-optimization in parallel and appends them
    /// to the cache (preserving all prior corridor indices, including RL-stable `0..6`).
    pub fn append_dynamic_corridors(
        &mut self,
        world: &CityWorld,
        demand: &DemandModel,
        new_corridors: &[CandidateCorridor],
        allowed_modes: &[TransitMode],
    ) -> Vec<usize> {
        if new_corridors.is_empty() {
            return Vec::new();
        }
        let zones = &demand.patterns.zones;
        let start_idx = self.templates.len();
        let per_corr: Vec<_> = new_corridors
            .par_iter()
            .map(|corr| {
                build_corridor_cache_entry(
                    world,
                    zones,
                    self.city_span_m,
                    &self.scc_mask,
                    &self.node_catchment,
                    corr,
                    allowed_modes,
                )
            })
            .collect();
        let mut added_ids = Vec::with_capacity(per_corr.len());
        for (i, (t, s, z)) in per_corr.into_iter().enumerate() {
            self.templates.push(t);
            self.street_segments.push(s);
            self.zone_coverage.push(z);
            added_ids.push(start_idx + i);
        }
        added_ids
    }

    /// Structural TNDP Empty-Tail Trimming: inspects peak segment loads along `base_cid` and,
    /// when leading/trailing outer segments carry `< 8%` of line peak ridership (removing `>= 2`
    /// dead stops while preserving `>= 4` stops and mode length/grade rules), synthesizes or reuses
    /// a trimmed corridor template in the cache.
    #[allow(clippy::too_many_arguments)]
    pub fn trim_corridor_from_segment_loads(
        &mut self,
        world: &CityWorld,
        demand: &DemandModel,
        corridors: &mut Vec<CandidateCorridor>,
        base_cid: usize,
        mode: TransitMode,
        seg_peak_pax: &[f32],
        allowed_modes: &[TransitMode],
    ) -> Option<usize> {
        let max_seg = seg_peak_pax.iter().copied().fold(0.0f32, f32::max);
        if max_seg <= 5.0 || seg_peak_pax.len() < 5 {
            return None;
        }
        let thresh = max_seg * 0.08;
        let first_seg = seg_peak_pax.iter().position(|&v| v >= thresh)?;
        let last_seg = seg_peak_pax.iter().rposition(|&v| v >= thresh)?;
        let first_stop = first_seg;
        let last_stop = last_seg + 1;
        let n_stops = seg_peak_pax.len() + 1;
        let active_stops = last_stop.saturating_sub(first_stop) + 1;
        let trimmed_stops = first_stop + (n_stops.saturating_sub(1 + last_stop));
        if trimmed_stops < 2 || active_stops < 4 {
            return None;
        }

        let base_tpl = self.get(base_cid, mode)?;
        if last_stop >= base_tpl.stop_xy.len() {
            return None;
        }
        let s_xy = base_tpl.stop_xy[first_stop];
        let e_xy = base_tpl.stop_xy[last_stop];
        let mid_idx = (first_stop + last_stop) / 2;
        let mid_xy = base_tpl.stop_xy[mid_idx];

        let valid_trimmed = |tpl: &PrecomputedLineTemplate| -> bool {
            tpl.length_m < base_tpl.length_m * 0.88 && tpl.stop_xy.len() >= 4
        };

        // Reuse an already-cached trimmed corridor ONLY when it satisfies the exact same
        // shortening (>= 12%) and stop-count (>= 4) invariants as newly synthesized templates!
        for c in corridors.iter() {
            let same_ends = (c.start_xy.distance_to(s_xy) < 350.0
                && c.end_xy.distance_to(e_xy) < 350.0)
                || (c.start_xy.distance_to(e_xy) < 350.0 && c.end_xy.distance_to(s_xy) < 350.0);
            if same_ends && c.id != base_cid {
                if let Some(tpl) = self.get(c.id, mode) {
                    if valid_trimmed(tpl) {
                        return Some(c.id);
                    }
                }
            }
        }

        let base_corr = corridors.get(base_cid)?;
        let mut hub_points = Vec::new();
        if last_stop - first_stop >= 4
            && s_xy.distance_to(mid_xy) >= 350.0
            && e_xy.distance_to(mid_xy) >= 350.0
        {
            hub_points.push(mid_xy);
        }
        let new_id = corridors.len();
        let trimmed = CandidateCorridor {
            id: new_id,
            label: format!("{} Trim", base_corr.label),
            role: base_corr.role,
            start_xy: s_xy,
            end_xy: e_xy,
            length_m: s_xy.distance_to(e_xy),
            daily_demand_score: base_corr.daily_demand_score,
            approx_max_grade_pct: base_corr.approx_max_grade_pct,
            hub_points,
        };
        let entry = build_corridor_cache_entry(
            world,
            &demand.patterns.zones,
            self.city_span_m,
            &self.scc_mask,
            &self.node_catchment,
            &trimmed,
            allowed_modes,
        );
        let Some(new_tpl) = entry.0[mode as usize].as_ref() else {
            return None;
        };
        if !valid_trimmed(new_tpl) {
            return None;
        }
        self.templates.push(entry.0);
        self.street_segments.push(entry.1);
        self.zone_coverage.push(entry.2);
        corridors.push(trimmed);
        Some(new_id)
    }

    #[inline]
    pub fn get(&self, corridor_idx: usize, mode: TransitMode) -> Option<&PrecomputedLineTemplate> {
        self.templates
            .get(corridor_idx)
            .and_then(|arr| arr[mode as usize].as_ref())
    }

    #[inline]
    pub fn supports(&self, corridor_idx: usize, mode: TransitMode) -> bool {
        self.get(corridor_idx, mode).is_some()
    }

    /// Length-weighted undirected street overlap `[0, 1]` between two surface corridors (built from
    /// `forward_edges ∪ reverse_edges`, invariant to travel direction and OSM way subdivision), or
    /// station-catchment overlap `[0, 1]` between two underground Metro corridors (allowing 1 free
    /// central interchange station so orthogonal crosses score `0.0` while parallel spokes score high).
    pub fn surface_edge_overlap_ratio(
        &self,
        c1: usize,
        m1: TransitMode,
        c2: usize,
        m2: TransitMode,
    ) -> f32 {
        if m1 == TransitMode::Metro && m2 == TransitMode::Metro {
            let Some(ta) = self.get(c1, TransitMode::Metro) else {
                return 0.0;
            };
            let Some(tb) = self.get(c2, TransitMode::Metro) else {
                return 0.0;
            };
            if ta.stop_xy.len() < 2 || tb.stop_xy.len() < 2 {
                return 0.0;
            }
            // Symmetric greedy 1-to-1 station matching within 650m so overlap(A, B) == overlap(B, A)
            // always, and two stops on one line can never double-match a single central hub!
            let r2 = 650.0f32 * 650.0f32;
            let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
            for (ia, pa) in ta.stop_xy.iter().enumerate() {
                for (ib, pb) in tb.stop_xy.iter().enumerate() {
                    let d2 = pa.distance_sq(*pb);
                    if d2 <= r2 {
                        pairs.push((d2, ia, ib));
                    }
                }
            }
            pairs.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let mut used_a = vec![false; ta.stop_xy.len()];
            let mut used_b = vec![false; tb.stop_xy.len()];
            let mut matched = 0usize;
            for (_, ia, ib) in pairs {
                if !used_a[ia] && !used_b[ib] {
                    used_a[ia] = true;
                    used_b[ib] = true;
                    matched += 1;
                }
            }
            let excess = matched.saturating_sub(1);
            let denom = ta
                .stop_xy
                .len()
                .min(tb.stop_xy.len())
                .saturating_sub(1)
                .max(1);
            return ((excess as f32) / (denom as f32)).clamp(0.0, 1.0);
        }
        if m1 == TransitMode::Metro || m2 == TransitMode::Metro {
            return 0.0;
        }
        let a = match self.street_segments.get(c1) {
            Some(arr) => &arr[m1 as usize],
            None => return 0.0,
        };
        let b = match self.street_segments.get(c2) {
            Some(arr) => &arr[m2 as usize],
            None => return 0.0,
        };
        if a.is_empty() || b.is_empty() {
            return 0.0;
        }
        let len_a: f32 = a.iter().map(|(_, l)| *l).sum();
        let len_b: f32 = b.iter().map(|(_, l)| *l).sum();
        let denom = len_a.min(len_b);
        if denom <= 1.0 {
            return 0.0;
        }
        let mut i = 0usize;
        let mut j = 0usize;
        let mut shared_len = 0.0f32;
        while i < a.len() && j < b.len() {
            match a[i].0.cmp(&b[j].0) {
                std::cmp::Ordering::Equal => {
                    shared_len += a[i].1.min(b[j].1);
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
            }
        }
        (shared_len / denom).clamp(0.0, 1.0)
    }

    /// Scores how much unmet car demand (`unmet_car_by_zone`) a corridor directly captures!
    #[inline]
    pub fn unmet_demand_score(&self, corridor_idx: usize, unmet_car_by_zone: &[f32]) -> f32 {
        let Some(cov) = self.zone_coverage.get(corridor_idx) else {
            return 0.0;
        };
        cov.iter()
            .filter_map(|&zi| unmet_car_by_zone.get(zi as usize))
            .sum()
    }
}

/// Feeders are strictly Bus-only; Trunks & Rings allow all surface/rail modes (subject to length & grade).
#[inline]
pub fn corridor_role_allows_mode(role: CorridorRole, mode: TransitMode) -> bool {
    match role {
        CorridorRole::Feeder => mode == TransitMode::Bus,
        CorridorRole::Ring => mode != TransitMode::Metro,
        CorridorRole::Trunk => true,
    }
}

/// Scales realistic minimum line length smoothly with city span so full-size cities never get
/// 2 km BRT stubs while tiny synthetic unit-test grids remain 100% feasible!
#[inline]
fn length_valid_for_mode(len_m: f32, mode: TransitMode, city_span_m: f32) -> bool {
    let min_m = match mode {
        TransitMode::Bus => (city_span_m * 0.22).clamp(350.0, 1600.0),
        TransitMode::Brt => (city_span_m * 0.36).clamp(500.0, 3200.0),
        TransitMode::Tram => (city_span_m * 0.34).clamp(500.0, 3000.0),
        TransitMode::Metro => (city_span_m * 0.45).clamp(700.0, 4200.0),
    };
    len_m >= min_m
}

fn compute_city_span(zones: &[demand_gen::H3ZoneSummary]) -> f32 {
    if zones.len() < 2 {
        return 2400.0;
    }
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
    (gx1 - gx0).max(gy1 - gy0).max(800.0)
}

/// Computes local urban catchment (residents + jobs within 300m) for every road node in O(N + Z)
/// using a 300m spatial hash grid, so auto-infilled stops snap onto the densest intersections!
fn build_node_catchment_scores(world: &CityWorld, demand: &DemandModel) -> Vec<f32> {
    let g = &world.graph;
    let n = g.num_nodes();
    if n == 0 || demand.patterns.zones.is_empty() {
        return vec![0.0; n];
    }
    let cell = 300.0f32;
    let inv = 1.0 / cell;
    let mut grid: HashMap<(i32, i32), f32> =
        HashMap::with_capacity(demand.patterns.zones.len() * 2);
    for z in &demand.patterns.zones {
        let cx = (z.center_xy.x * inv).floor() as i32;
        let cy = (z.center_xy.y * inv).floor() as i32;
        let act = (z.residents as f32) + (z.jobs as f32) * 1.4;
        *grid.entry((cx, cy)).or_insert(0.0) += act;
    }
    let mut scores = vec![0.0f32; n];
    for (u, xy) in g.node_xy.iter().enumerate() {
        let cx = (xy.x * inv).floor() as i32;
        let cy = (xy.y * inv).floor() as i32;
        let mut s = 0.0f32;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(&v) = grid.get(&(cx + dx, cy + dy)) {
                    let w = if dx == 0 && dy == 0 { 1.0 } else { 0.35 };
                    s += v * w;
                }
            }
        }
        scores[u] = s;
    }
    scores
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

/// Discovers `1..=8` major urban transit interchange hubs by combining:
/// 1. Urban arterial passenger flow centrality (excluding limited-access Motorways/Trunks!)
/// 2. Local H3 employment & residential gravity
/// 3. Major civic / rail `TransitHub` POIs (e.g. Hauptbahnhof, Hauptwache, Luisenplatz)
/// Automatically locates real polycentric urban hubs without any city-specific hardcoding!
pub fn discover_major_hubs(
    world: &CityWorld,
    demand: &DemandModel,
    arterial_edge_flows: Option<&[f32]>,
) -> Vec<MetersXY> {
    let zones = &demand.patterns.zones;
    if zones.is_empty() {
        return Vec::new();
    }
    let city_span = compute_city_span(zones);
    let max_hubs = if city_span >= 8_000.0 {
        8usize
    } else if city_span >= 4_500.0 {
        6usize
    } else {
        4usize
    };
    let hub_sep = (city_span * 0.14).clamp(550.0, 1250.0);

    // Project non-Motorway arterial edge flows onto a 250m grid so every H3 zone gets its true street flow centrality!
    let mut flow_grid: HashMap<(i32, i32), f32> = HashMap::new();
    let mut max_flow = 1.0f32;
    if let Some(flows) = arterial_edge_flows {
        let g = &world.graph;
        let inv = 1.0 / 250.0f32;
        for (ei, &f) in flows.iter().enumerate() {
            if f <= 0.1 || ei >= g.num_edges() {
                continue;
            }
            if matches!(
                g.edge_road_class[ei],
                RoadClass::Motorway | RoadClass::Trunk
            ) {
                continue;
            }
            let arterial_bonus = match g.edge_road_class[ei] {
                RoadClass::Primary | RoadClass::Secondary => 1.3,
                RoadClass::Tertiary => 1.0,
                _ => 0.45,
            };
            let len_w = g.edge_length_m[ei] / 100.0;
            let xy = g.node_xy[g.edge_targets[ei].as_usize()];
            let key = ((xy.x * inv).floor() as i32, (xy.y * inv).floor() as i32);
            let e = flow_grid.entry(key).or_insert(0.0);
            *e += f * arterial_bonus * len_w;
            if *e > max_flow {
                max_flow = *e;
            }
        }
    }

    // Project major TransitHub / Civic / University POIs onto the same 250m grid so central stations
    // & downtown plazas naturally anchor interchange hubs!
    let mut poi_grid: HashMap<(i32, i32), f32> = HashMap::new();
    let mut max_poi = 1.0f32;
    for poi in &world.pois {
        let w = match poi.kind {
            core_types::PoiKind::TransitHub => poi.weight * 3.0,
            core_types::PoiKind::University | core_types::PoiKind::Hospital => poi.weight * 1.4,
            core_types::PoiKind::Mall | core_types::PoiKind::OfficeCluster => poi.weight * 1.2,
            _ => 0.0,
        };
        if w > 0.0 {
            let key = (
                (poi.xy.x / 250.0).floor() as i32,
                (poi.xy.y / 250.0).floor() as i32,
            );
            let e = poi_grid.entry(key).or_insert(0.0);
            *e += w;
            if *e > max_poi {
                max_poi = *e;
            }
        }
    }

    // Smooth zone activity over 450m neighborhood so H3 Res 9 fine hexes capture real multi-block
    // urban cores (e.g. Hauptwache + Zeil + Hauptbahnhof) instead of single-building spikes!
    let r_smooth2 = 450.0f32 * 450.0f32;
    let smoothed_act: Vec<f32> = zones
        .iter()
        .map(|z| {
            let mut s = 0.0f32;
            for other in zones {
                let d2 = z.center_xy.distance_sq(other.center_xy);
                if d2 <= r_smooth2 {
                    let w = 1.0 - 0.65 * (d2 / r_smooth2);
                    s += ((other.jobs as f32) * 2.0 + (other.residents as f32)) * w;
                }
            }
            s
        })
        .collect();
    let max_act = smoothed_act.iter().copied().fold(1.0f32, f32::max);

    let mut ranked: Vec<(f32, MetersXY)> = Vec::with_capacity(zones.len());
    for (zi, z) in zones.iter().enumerate() {
        if is_in_water(world, z.center_xy) {
            continue;
        }
        let act_norm = smoothed_act[zi] / max_act;
        let cx = (z.center_xy.x / 250.0).floor() as i32;
        let cy = (z.center_xy.y / 250.0).floor() as i32;
        let flow_norm = if !flow_grid.is_empty() {
            let mut fsum = 0.0f32;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(&v) = flow_grid.get(&(cx + dx, cy + dy)) {
                        fsum += v;
                    }
                }
            }
            (fsum / (max_flow * 2.5)).min(1.4)
        } else {
            0.0
        };
        let poi_norm = if !poi_grid.is_empty() {
            let mut psum = 0.0f32;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(&v) = poi_grid.get(&(cx + dx, cy + dy)) {
                        psum += v;
                    }
                }
            }
            (psum / (max_poi * 1.8)).min(1.2)
        } else {
            0.0
        };
        let score = if !flow_grid.is_empty() {
            0.48 * act_norm + 0.34 * flow_norm + 0.18 * poi_norm
        } else {
            0.78 * act_norm + 0.22 * poi_norm
        };
        ranked.push((score, z.center_xy));
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut hubs: Vec<MetersXY> = Vec::new();
    for (_, xy) in ranked {
        if hubs.iter().all(|h| h.distance_to(xy) >= hub_sep) {
            hubs.push(xy);
            if hubs.len() >= max_hubs {
                break;
            }
        }
    }
    hubs
}

/// Discovers ranked, spatially diverse high-demand corridors (compatible wrapper for RL env & tests).
pub fn discover_candidate_corridors(
    world: &CityWorld,
    demand: &DemandModel,
    max_corridors: usize,
) -> Vec<CandidateCorridor> {
    discover_candidate_corridors_with_flows(world, demand, None, max_corridors).0
}

/// Discovers a rich European-style transit corridor skeleton anchored on real arterial gravity hubs:
/// - **Indices `0..4` (RL-stable):** Paired opposite-sector **Through-Diameters** converging on Hub 0
///   (e.g. N↔S, W↔E, NE↔SW, NW↔SE through Luisenplatz!).
/// - **Remaining Trunks:** Inter-hub spines (e.g. Hbf ↔ Luisenplatz extended outward) + top H3 desire backbones.
/// - **Rings (`CorridorRole::Ring`):** Tangential orbital chords linking outer district anchors.
/// - **Feeders (`CorridorRole::Feeder`, Bus-only):** Peripheral residential clusters snapped directly into hubs/trunks.
///
/// Returns `(corridors, discovered_hubs)`.
pub fn discover_candidate_corridors_with_flows(
    world: &CityWorld,
    demand: &DemandModel,
    arterial_edge_flows: Option<&[f32]>,
    max_corridors: usize,
) -> (Vec<CandidateCorridor>, Vec<MetersXY>) {
    let zones = &demand.patterns.zones;
    let desires = &demand.patterns.top_desire_lines;
    let city_span = compute_city_span(zones);

    let min_corridor_len = (city_span * 0.25)
        .clamp(400.0, 1200.0)
        .min(city_span * 0.45);
    let dedup_radius = (city_span * 0.095).clamp(200.0, 420.0);

    let hubs = discover_major_hubs(world, demand, arterial_edge_flows);
    let core_hub = hubs.first().copied();

    // Reserve slots above 10 for Ring & Feeder corridors while keeping `0..6` strictly Trunk/RL-stable!
    let trunk_limit = if max_corridors >= 24 {
        (max_corridors * 54) / 100
    } else if max_corridors > 10 {
        max_corridors - 6
    } else {
        max_corridors
    };

    let mut selected: Vec<CandidateCorridor> = Vec::new();
    let base_desire_score = desires
        .iter()
        .take(30)
        .map(|dl| (dl.daily_trips as f32) * (dl.distance_m / 1000.0).clamp(0.8, 6.0))
        .fold(500.0f32, f32::max);

    let is_duplicate = |list: &[CandidateCorridor], a: MetersXY, b: MetersXY, rad: f32| -> bool {
        list.iter().any(|c| {
            let same = c.start_xy.distance_to(a) < rad && c.end_xy.distance_to(b) < rad;
            let rev = c.start_xy.distance_to(b) < rad && c.end_xy.distance_to(a) < rad;
            same || rev
        })
    };

    // -----------------------------------------------------------------------
    // 1. Hub-Anchored Through-Diameters (8 angular 45° sectors paired across Hub 0!)
    //    Guarantees every major trunk converges on the EXACT SAME Takt interchange hub!
    // -----------------------------------------------------------------------
    let mut sector_anchors: [Option<(f32, MetersXY)>; 8] = [None; 8];
    let max_zone_act = zones
        .iter()
        .map(|z| (z.residents as f32) + (z.jobs as f32) * 1.15)
        .fold(1.0f32, f32::max);
    let min_urban_act = (max_zone_act * 0.06).clamp(10.0, 180.0);

    if let Some(hub0) = core_hub {
        let min_r = (city_span * 0.16).max(400.0);
        let max_r = (city_span * 0.48).max(min_r + 300.0);
        for z in zones {
            if is_in_water(world, z.center_xy) {
                continue;
            }
            let d = z.center_xy.distance_to(hub0);
            if d < min_r || d > max_r {
                continue;
            }
            let act = (z.residents as f32) + (z.jobs as f32) * 1.15;
            if act < min_urban_act {
                continue;
            }
            // Concave distance weighting: favors genuine populated urban districts at useful
            // transit reach without artificially pushing terminals onto empty bbox borders.
            let radial_w = ((d / min_r).sqrt()).clamp(0.75, 1.35);
            let sc = act * radial_w;
            let ang = (z.center_xy.y - hub0.y).atan2(z.center_xy.x - hub0.x);
            let bin = (((ang + std::f32::consts::PI) / std::f32::consts::TAU) * 8.0)
                .floor()
                .rem_euclid(8.0) as usize;
            let replace = match sector_anchors[bin] {
                None => true,
                Some((prev_sc, _)) => sc > prev_sc,
            };
            if replace {
                sector_anchors[bin] = Some((sc, z.center_xy));
            }
        }

        // Pair opposite 45° sectors (0↔4, 1↔5, 2↔6, 3↔7) through Hub 0, sorted by combined demand!
        let mut diameters: Vec<(f32, MetersXY, MetersXY)> = Vec::new();
        for s in 0..4 {
            if let (Some((sc_a, xy_a)), Some((sc_b, xy_b))) =
                (sector_anchors[s], sector_anchors[s + 4])
            {
                let d_ab = xy_a.distance_to(hub0) + hub0.distance_to(xy_b);
                if d_ab >= min_corridor_len {
                    diameters.push((sc_a + sc_b, xy_a, xy_b));
                }
            }
        }
        diameters.sort_by(|a, b| b.0.total_cmp(&a.0));

        for (idx_d, (_, a, b)) in diameters.into_iter().enumerate() {
            if selected.len() >= trunk_limit {
                break;
            }
            if is_duplicate(&selected, a, b, dedup_radius) {
                continue;
            }
            let len = a.distance_to(hub0) + hub0.distance_to(b);
            let grade = estimate_corridor_grade(world, a, hub0)
                .max(estimate_corridor_grade(world, hub0, b));
            let id = selected.len();
            selected.push(CandidateCorridor {
                id,
                label: format!("Diameter {}", idx_d + 1),
                role: CorridorRole::Trunk,
                start_xy: a,
                end_xy: b,
                length_m: len,
                daily_demand_score: base_desire_score * (1.25 - 0.08 * (idx_d as f32)),
                approx_max_grade_pct: grade,
                hub_points: vec![hub0],
            });
        }

        // -------------------------------------------------------------------
        // 2. Polycentric Inter-Hub Cross-City Spines (Outer A -> Hub i -> Hub j -> Outer B!)
        //    Extends BOTH ends along the aligned hub-to-hub axis (<= 45 deg deflection) so Metro &
        //    Tram lines form true 6–12 km multi-hub backbones (e.g. Bockenheim -> Hbf -> Hauptwache -> Ostend)!
        // -------------------------------------------------------------------
        let find_aligned_outer = |from_hub: MetersXY, dir_x: f32, dir_y: f32| -> Option<MetersXY> {
            let dlen = (dir_x * dir_x + dir_y * dir_y).sqrt().max(1e-3);
            let (ux, uy) = (dir_x / dlen, dir_y / dlen);
            let mut best: Option<(f32, MetersXY)> = None;
            let min_ext = (city_span * 0.14).clamp(450.0, 1400.0);
            let max_ext = (city_span * 0.50).max(min_ext + 400.0);
            for z in zones {
                if is_in_water(world, z.center_xy) {
                    continue;
                }
                let vx = z.center_xy.x - from_hub.x;
                let vy = z.center_xy.y - from_hub.y;
                let dist = (vx * vx + vy * vy).sqrt();
                if dist < min_ext || dist > max_ext {
                    continue;
                }
                let dot = (ux * vx + uy * vy) / dist;
                if dot < 0.72 {
                    continue; // Keep deflection <= ~44 deg for smooth >=250m Metro & Tram geometry!
                }
                let act = (z.residents as f32) + (z.jobs as f32) * 1.1;
                if act < min_urban_act {
                    continue;
                }
                let sc = act * dot * ((dist / min_ext).sqrt()).clamp(0.8, 1.5);
                if best.map(|(bs, _)| sc > bs).unwrap_or(true) {
                    best = Some((sc, z.center_xy));
                }
            }
            best.map(|(_, xy)| xy)
        };

        let mut hub_pairs: Vec<(MetersXY, MetersXY)> = Vec::new();
        for &sec_hub in hubs.iter().skip(1) {
            hub_pairs.push((hub0, sec_hub));
        }
        // Also pair secondary core hubs (e.g. Hub 1 <-> Hub 2, Hub 1 <-> Hub 3) for polycentric cities!
        if hubs.len() >= 3 {
            hub_pairs.push((hubs[1], hubs[2]));
        }
        if hubs.len() >= 4 {
            hub_pairs.push((hubs[1], hubs[3]));
            hub_pairs.push((hubs[2], hubs[3]));
        }

        for (ha, hb) in hub_pairs {
            if selected.len() >= trunk_limit {
                break;
            }
            let dx = hb.x - ha.x;
            let dy = hb.y - ha.y;
            let ext_a = find_aligned_outer(ha, -dx, -dy);
            let ext_b = find_aligned_outer(hb, dx, dy);

            let mut pts: Vec<MetersXY> = Vec::with_capacity(4);
            if let Some(ea) = ext_a {
                pts.push(ea);
            }
            pts.push(ha);
            pts.push(hb);
            if let Some(eb) = ext_b {
                pts.push(eb);
            }
            let a = *pts.first().unwrap();
            let b = *pts.last().unwrap();
            let mid_hubs: Vec<MetersXY> = pts[1..pts.len() - 1].to_vec();
            let len: f32 = pts.windows(2).map(|w| w[0].distance_to(w[1])).sum();
            if len < min_corridor_len || is_duplicate(&selected, a, b, dedup_radius * 0.85) {
                continue;
            }
            let grade = pts
                .windows(2)
                .map(|w| estimate_corridor_grade(world, w[0], w[1]))
                .fold(0.0f32, f32::max);
            let id = selected.len();
            selected.push(CandidateCorridor {
                id,
                label: format!("Hub Spine {}", id + 1),
                role: CorridorRole::Trunk,
                start_xy: a,
                end_xy: b,
                length_m: len,
                daily_demand_score: base_desire_score * 1.12,
                approx_max_grade_pct: grade,
                hub_points: mid_hubs,
            });
        }

        // Secondary-hub diameters (Hub 1 & Hub 2): break monocentric single-hub bottleneck!
        for &sec_hub in hubs.iter().skip(1).take(2) {
            if selected.len() >= trunk_limit {
                break;
            }
            let mut sec_anchors: [Option<(f32, MetersXY)>; 8] = [None; 8];
            for z in zones {
                if is_in_water(world, z.center_xy) {
                    continue;
                }
                let d = z.center_xy.distance_to(sec_hub);
                if d < min_r || d > max_r {
                    continue;
                }
                let act = (z.residents as f32) + (z.jobs as f32) * 1.15;
                if act < min_urban_act {
                    continue;
                }
                let sc = act * ((d / min_r).sqrt()).clamp(0.75, 1.35);
                let ang = (z.center_xy.y - sec_hub.y).atan2(z.center_xy.x - sec_hub.x);
                let bin = (((ang + std::f32::consts::PI) / std::f32::consts::TAU) * 8.0)
                    .floor()
                    .rem_euclid(8.0) as usize;
                if sec_anchors[bin].map(|(ps, _)| sc > ps).unwrap_or(true) {
                    sec_anchors[bin] = Some((sc, z.center_xy));
                }
            }
            let mut sec_diams: Vec<(f32, MetersXY, MetersXY)> = Vec::new();
            for s in 0..4 {
                if let (Some((sa, xa)), Some((sb, xb))) = (sec_anchors[s], sec_anchors[s + 4]) {
                    if xa.distance_to(sec_hub) + sec_hub.distance_to(xb) >= min_corridor_len {
                        sec_diams.push((sa + sb, xa, xb));
                    }
                }
            }
            sec_diams.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, a, b) in sec_diams.into_iter().take(3) {
                if selected.len() >= trunk_limit {
                    break;
                }
                if is_duplicate(&selected, a, b, dedup_radius) {
                    continue;
                }
                let len = a.distance_to(sec_hub) + sec_hub.distance_to(b);
                let grade = estimate_corridor_grade(world, a, sec_hub)
                    .max(estimate_corridor_grade(world, sec_hub, b));
                let id = selected.len();
                selected.push(CandidateCorridor {
                    id,
                    label: format!("Cross-Hub {}", id + 1),
                    role: CorridorRole::Trunk,
                    start_xy: a,
                    end_xy: b,
                    length_m: len,
                    daily_demand_score: base_desire_score * 1.0,
                    approx_max_grade_pct: grade,
                    hub_points: vec![sec_hub],
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // 2b. Flow-Driven Arterial Spines (extracted directly from routed 24h street flows,
    //     zero assumption that the city is monocentric or radial!)
    // -----------------------------------------------------------------------
    if let Some(flows) = arterial_edge_flows {
        let max_spines = (max_corridors / 5).clamp(6, 20);
        let spines = extract_flow_driven_spines(
            world,
            flows,
            min_corridor_len,
            (city_span * 0.85).max(min_corridor_len + 800.0),
            max_spines,
        );
        for (idx_s, (a, mid, b, flow_sc)) in spines.into_iter().enumerate() {
            if selected.len() >= trunk_limit {
                break;
            }
            if is_in_water(world, a) || is_in_water(world, b) {
                continue;
            }
            if is_duplicate(&selected, a, b, dedup_radius) {
                continue;
            }
            let (len, grade, mid_hubs) = match mid {
                Some(m) if a.distance_to(m) >= 350.0 && m.distance_to(b) >= 350.0 => (
                    a.distance_to(m) + m.distance_to(b),
                    estimate_corridor_grade(world, a, m).max(estimate_corridor_grade(world, m, b)),
                    vec![m],
                ),
                _ => (
                    a.distance_to(b),
                    estimate_corridor_grade(world, a, b),
                    Vec::new(),
                ),
            };
            if len < min_corridor_len {
                continue;
            }
            let id = selected.len();
            selected.push(CandidateCorridor {
                id,
                label: format!("Flow Spine {}", idx_s + 1),
                role: CorridorRole::Trunk,
                start_xy: a,
                end_xy: b,
                length_m: len,
                daily_demand_score: base_desire_score * (1.15 - 0.06 * idx_s as f32).max(0.6)
                    + flow_sc.min(base_desire_score),
                approx_max_grade_pct: grade,
                hub_points: mid_hubs,
            });
        }
    }

    // -----------------------------------------------------------------------
    // 3. Top Urban Desire-Line Backbones (filtering out pure motorway-border gateway spikes!)
    // -----------------------------------------------------------------------
    let zone_act = |zi: u16| -> f32 {
        zones
            .get(zi as usize)
            .map(|z| (z.residents as f32) + (z.jobs as f32) * 1.15)
            .unwrap_or(0.0)
    };
    let mut raw_desires: Vec<(MetersXY, MetersXY, f32)> = desires
        .iter()
        .take(100)
        .filter(|dl| {
            dl.distance_m >= min_corridor_len
                && dl.daily_trips > 0
                && zone_act(dl.from_zone) >= min_urban_act
                && zone_act(dl.to_zone) >= min_urban_act
        })
        .map(|dl| {
            // Concave length factor: prioritize high ridership without artificially favoring bbox corners
            let sc = (dl.daily_trips as f32) * (dl.distance_m / 1000.0).sqrt().clamp(0.8, 2.8);
            (dl.from_xy, dl.to_xy, sc)
        })
        .collect();
    raw_desires.sort_by(|a, b| b.2.total_cmp(&a.2));

    for (a, b, score) in raw_desires {
        if selected.len() >= trunk_limit {
            break;
        }
        if is_in_water(world, a) || is_in_water(world, b) {
            continue;
        }
        if is_duplicate(&selected, a, b, dedup_radius) {
            continue;
        }
        // If chord passes within 650m of a major hub, snap cleanly through that hub for transfer synergy!
        let mut mid_hubs = Vec::new();
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len2 = (dx * dx + dy * dy).max(1.0);
        for &h in &hubs {
            let t = ((h.x - a.x) * dx + (h.y - a.y) * dy) / len2;
            if (0.20..=0.80).contains(&t) {
                let proj = MetersXY::new(a.x + t * dx, a.y + t * dy);
                if proj.distance_to(h) <= 650.0 {
                    mid_hubs.push(h);
                    break;
                }
            }
        }
        let len = if let Some(&h) = mid_hubs.first() {
            a.distance_to(h) + h.distance_to(b)
        } else {
            a.distance_to(b)
        };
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
            hub_points: mid_hubs,
        });
    }

    // Safety fallback for tiny synthetic grids where all desire lines are short
    if selected.is_empty() {
        if let Some(dl) = desires
            .iter()
            .find(|d| d.distance_m >= 150.0 && d.daily_trips > 0)
        {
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

    // -----------------------------------------------------------------------
    // 4. Tangential / Orbital Ring Corridors (true angular separation 60°..135° around Hub 0!)
    // -----------------------------------------------------------------------
    let ring_budget = if max_corridors >= 64 {
        (max_corridors / 6).clamp(10, 18)
    } else if max_corridors >= 24 {
        8
    } else {
        2
    };
    let mut added_rings = 0usize;
    let present_sectors: Vec<(usize, f32, MetersXY)> = if let Some(hub0) = core_hub {
        sector_anchors
            .iter()
            .enumerate()
            .filter_map(|(i, opt)| {
                opt.map(|(_, xy)| {
                    let ang = (xy.y - hub0.y).atan2(xy.x - hub0.x);
                    (i, ang, xy)
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    if let (Some(hub0), true) = (
        core_hub,
        present_sectors.len() >= 2 && selected.len() < max_corridors,
    ) {
        let ang_diff = |a: f32, b: f32| -> f32 {
            let mut d = (b - a).rem_euclid(std::f32::consts::TAU);
            if d > std::f32::consts::PI {
                d = std::f32::consts::TAU - d;
            }
            d
        };
        let mut ring_candidates: Vec<(f32, MetersXY, Option<MetersXY>, MetersXY)> = Vec::new();
        for i in 0..present_sectors.len() {
            for j in (i + 1)..present_sectors.len() {
                let (_, ang_a, a) = present_sectors[i];
                let (_, ang_b, b) = present_sectors[j];
                let dtheta = ang_diff(ang_a, ang_b);
                // Strictly tangential/orbital arcs (60°..135°), never cross-core diameters or coastal wraps!
                if !(60.0_f32.to_radians()..=135.0_f32.to_radians()).contains(&dtheta) {
                    continue;
                }
                // Pick an intermediate outer sector anchor if one lies cleanly inside the shorter arc (a..b)
                let mid_opt = present_sectors
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| k != i && k != j)
                    .filter_map(|(_, &(_, ang_m, m_xy))| {
                        let da = ang_diff(ang_a, ang_m);
                        let db = ang_diff(ang_m, ang_b);
                        if (da + db - dtheta).abs() < 0.15 && da > 0.25 && db > 0.25 {
                            Some(((da - db).abs(), m_xy))
                        } else {
                            None
                        }
                    })
                    .min_by(|x, y| x.0.total_cmp(&y.0))
                    .map(|(_, m_xy)| m_xy);

                // Ensure the direct chord (when no mid anchor exists) stays outside the central hub
                if mid_opt.is_none() {
                    let dx = b.x - a.x;
                    let dy = b.y - a.y;
                    let l2 = (dx * dx + dy * dy).max(1.0);
                    let t = (((hub0.x - a.x) * dx + (hub0.y - a.y) * dy) / l2).clamp(0.0, 1.0);
                    let proj = MetersXY::new(a.x + t * dx, a.y + t * dy);
                    if proj.distance_to(hub0) < city_span * 0.12 {
                        continue;
                    }
                }
                let len = match mid_opt {
                    Some(m) => a.distance_to(m) + m.distance_to(b),
                    None => a.distance_to(b),
                };
                if len >= min_corridor_len {
                    // Favor ~90° (1.57 rad) orbital arcs with an intermediate outer anchor
                    let score = 1.0 - (dtheta - std::f32::consts::FRAC_PI_2).abs()
                        + if mid_opt.is_some() { 0.35 } else { 0.0 };
                    ring_candidates.push((score, a, mid_opt, b));
                }
            }
        }
        ring_candidates.sort_by(|x, y| y.0.total_cmp(&x.0));
        for (_, a, mid_opt, b) in ring_candidates {
            if selected.len() >= max_corridors || added_rings >= ring_budget {
                break;
            }
            if is_duplicate(&selected, a, b, dedup_radius) {
                continue;
            }
            let (len, grade, mid_hubs) = match mid_opt {
                Some(mid) => (
                    a.distance_to(mid) + mid.distance_to(b),
                    estimate_corridor_grade(world, a, mid)
                        .max(estimate_corridor_grade(world, mid, b)),
                    vec![mid],
                ),
                None => (
                    a.distance_to(b),
                    estimate_corridor_grade(world, a, b),
                    Vec::new(),
                ),
            };
            let id = selected.len();
            selected.push(CandidateCorridor {
                id,
                label: format!("Ring {}", added_rings + 1),
                role: CorridorRole::Ring,
                start_xy: a,
                end_xy: b,
                length_m: len,
                daily_demand_score: base_desire_score * 0.55,
                approx_max_grade_pct: grade,
                hub_points: mid_hubs,
            });
            added_rings += 1;
        }
    }

    // -----------------------------------------------------------------------
    // 5. Hub-Snapped Residential Bus Feeders (strictly Bus-only!)
    // -----------------------------------------------------------------------
    if selected.len() < max_corridors && !hubs.is_empty() {
        let feeder_min_len = (min_corridor_len * 0.72)
            .clamp(350.0, 1100.0)
            .min(city_span * 0.45);
        let mut by_res: Vec<usize> = (0..zones.len()).collect();
        by_res.sort_by(|&a, &b| zones[b].residents.cmp(&zones[a].residents));

        let mut added_feeders = 0usize;
        for &zi in &by_res {
            if selected.len() >= max_corridors {
                break;
            }
            let z = &zones[zi];
            if z.residents < 80 || is_in_water(world, z.center_xy) {
                continue;
            }
            let Some(&hub) = hubs.iter().min_by(|a, b| {
                a.distance_to(z.center_xy)
                    .total_cmp(&b.distance_to(z.center_xy))
            }) else {
                continue;
            };
            let len = z.center_xy.distance_to(hub);
            if len < feeder_min_len || len > city_span * 0.65 {
                continue;
            }
            if is_duplicate(&selected, z.center_xy, hub, dedup_radius * 0.8) {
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
    }

    (selected, hubs)
}

/// Import may run before demand generation. Sample road nodes and fall back to
/// a full scan for the first dry node if all sampled nodes are in water.
pub fn road_depot_sites(world: &CityWorld) -> Vec<(f32, MetersXY)> {
    let nodes = &world.graph.node_xy;
    let step = (nodes.len() / 128).max(1);
    let mut sites: Vec<_> = nodes
        .iter()
        .step_by(step)
        .copied()
        .filter(|&xy| !is_in_water(world, xy))
        .map(|xy| (estimate_depot_land_multiplier(world, xy), xy))
        .collect();
    if sites.is_empty() && step > 1 {
        if let Some(&xy) = nodes.iter().find(|&&xy| !is_in_water(world, xy)) {
            sites.push((estimate_depot_land_multiplier(world, xy), xy));
        }
    }
    sites
}

/// Extracts up to `max_spines` continuous high-flow arterial spines directly from simulated
/// or routed 24h edge flows (`arterial_edge_flows`), peeling covered flow after each spine so
/// independent corridors emerge naturally for monocentric, polycentric, or linear cities.
fn extract_flow_driven_spines(
    world: &CityWorld,
    flows: &[f32],
    min_len_m: f32,
    max_len_m: f32,
    max_spines: usize,
) -> Vec<(MetersXY, Option<MetersXY>, MetersXY, f32)> {
    let g = &world.graph;
    let m = g.num_edges();
    let n = g.num_nodes();
    if m == 0 || n == 0 || flows.len() < m {
        return Vec::new();
    }

    // Build undirected residual flow per arterial edge (excluding Motorways/Trunks where urban transit stops cannot sit)
    let mut residual = vec![0.0f32; m];
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for e in 0..m {
        if matches!(
            g.edge_road_class[e],
            RoadClass::Motorway | RoadClass::Trunk | RoadClass::Service | RoadClass::Track
        ) {
            continue;
        }
        let f = flows[e];
        if f <= 1.0 {
            continue;
        }
        let u = g.edge_sources[e].as_usize();
        let v = g.edge_targets[e].as_usize();
        if u == v || u >= n || v >= n {
            continue;
        }
        let twin_f = if g.edge_twins[e].is_valid() {
            flows
                .get(g.edge_twins[e].as_usize())
                .copied()
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let combined = f + twin_f;
        residual[e] = combined;
        adj[u].push((v, e));
        adj[v].push((u, e));
    }

    let mut out = Vec::new();
    for _ in 0..max_spines {
        // Pick the highest-residual-flow arterial seed edge
        let mut best_e = None;
        let mut best_f = 0.0f32;
        for (e, &f) in residual.iter().enumerate() {
            if f > best_f {
                best_f = f;
                best_e = Some(e);
            }
        }
        let Some(seed_e) = best_e else {
            break;
        };
        if best_f < 10.0 {
            break;
        }
        let min_continue_f = best_f * 0.14;
        let u0 = g.edge_sources[seed_e].as_usize();
        let v0 = g.edge_targets[seed_e].as_usize();

        let walk_dir = |start_node: usize,
                        prev_node: usize,
                        visited: &mut Vec<bool>,
                        max_walk: f32|
         -> (Vec<usize>, Vec<usize>, f32) {
            let mut nodes = vec![start_node];
            let mut edges = Vec::new();
            let mut cur = start_node;
            let mut prev = prev_node;
            let mut dist = 0.0f32;
            while dist < max_walk {
                let p_xy = g.node_xy[prev];
                let c_xy = g.node_xy[cur];
                let dx = c_xy.x - p_xy.x;
                let dy = c_xy.y - p_xy.y;
                let dlen = (dx * dx + dy * dy).sqrt().max(1e-3);
                let (ux, uy) = (dx / dlen, dy / dlen);

                let mut next_pick = None;
                let mut next_sc = 0.0f32;
                for &(nb, ei) in &adj[cur] {
                    if nb == prev || visited[nb] {
                        continue;
                    }
                    let rf = residual[ei];
                    if rf < min_continue_f {
                        continue;
                    }
                    let n_xy = g.node_xy[nb];
                    let vx = n_xy.x - c_xy.x;
                    let vy = n_xy.y - c_xy.y;
                    let vlen = (vx * vx + vy * vy).sqrt().max(1e-3);
                    let dot = (ux * vx + uy * vy) / vlen;
                    // Smooth forward continuation (<= ~75° bend)
                    if dot < 0.25 {
                        continue;
                    }
                    let sc = rf * (0.55 + 0.45 * dot);
                    if sc > next_sc {
                        next_sc = sc;
                        next_pick = Some((nb, ei));
                    }
                }
                let Some((nb, ei)) = next_pick else {
                    break;
                };
                visited[nb] = true;
                dist += g.edge_length_m[ei];
                nodes.push(nb);
                edges.push(ei);
                prev = cur;
                cur = nb;
            }
            (nodes, edges, dist)
        };

        let mut visited = vec![false; n];
        visited[u0] = true;
        visited[v0] = true;
        let half_max = max_len_m * 0.5;
        let (fwd_nodes, fwd_edges, fwd_d) = walk_dir(v0, u0, &mut visited, half_max);
        let (bwd_nodes, bwd_edges, bwd_d) = walk_dir(u0, v0, &mut visited, half_max);

        // Peel residual flow along all traversed edges (and their twins) so subsequent spines diversify
        let mut spine_edges = Vec::with_capacity(fwd_edges.len() + bwd_edges.len() + 1);
        spine_edges.push(seed_e);
        spine_edges.extend(fwd_edges);
        spine_edges.extend(bwd_edges);
        for &ei in &spine_edges {
            residual[ei] *= 0.18;
            let tw = g.edge_twins[ei];
            if tw.is_valid() {
                residual[tw.as_usize()] *= 0.18;
            }
        }

        let total_d = fwd_d + bwd_d + g.edge_length_m[seed_e];
        if total_d < min_len_m {
            continue;
        }
        let mut full_nodes = Vec::with_capacity(bwd_nodes.len() + fwd_nodes.len());
        for &nd in bwd_nodes.iter().rev() {
            full_nodes.push(nd);
        }
        full_nodes.extend(fwd_nodes);
        if full_nodes.len() < 2 {
            continue;
        }
        let start_xy = g.node_xy[*full_nodes.first().unwrap()];
        let end_xy = g.node_xy[*full_nodes.last().unwrap()];
        let mid_xy = g.node_xy[full_nodes[full_nodes.len() / 2]];
        if start_xy.distance_to(end_xy) < min_len_m * 0.55 {
            continue; // Reject looping paths that fold back onto themselves
        }
        out.push((start_xy, Some(mid_xy), end_xy, best_f));
    }
    out
}

/// Precomputes ranked dry, low-land-cost peripheral depot candidate sites ONCE per optimization run.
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
        candidates = road_depot_sites(world);
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    candidates.truncate(48);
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
            (land + dist_km * 0.45, xy)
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
