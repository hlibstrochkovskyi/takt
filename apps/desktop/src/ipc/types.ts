export interface LonLat {
  lon: number;
  lat: number;
}

export interface MetersXY {
  x: number;
  y: number;
}

export interface BBox {
  min_lon: number;
  min_lat: number;
  max_lon: number;
  max_lat: number;
}

export interface LocalProj {
  origin: LonLat;
  meters_per_deg_lon: number;
  meters_per_deg_lat: number;
}

export interface CityMeta {
  id: string;
  name: string;
  bbox: BBox;
  buffered_bbox: BBox;
  proj: LocalProj;
  area_km2: number;
  created_unix_s: number;
  source: string;
}

export interface CachedCitySummary {
  id: string;
  name: string;
  bbox: BBox;
  area_km2: number;
  num_nodes: number;
  num_edges: number;
  num_buildings: number;
  num_water_bodies: number;
  num_gateways: number;
  min_elev_m: number;
  max_elev_m: number;
  file_size_bytes: number;
  format_version: number;
  source: string;
  created_unix_s: number;
  bundle_path: string;
}

export interface GatewayDto {
  x: number;
  y: number;
  road_class: number;
  inflow_weight: number;
}

export interface WaterDto {
  polygon: [number, number][];
  is_river: boolean;
}

export interface CityStatsDto {
  num_nodes: number;
  num_edges: number;
  num_buildings: number;
  num_pois: number;
  num_water_bodies: number;
  num_gateways: number;
  steep_edges_gt6: number;
  steep_edges_gt8: number;
  min_elev_m: number;
  max_elev_m: number;
  max_grade_pct: number;
  estimated_population: number;
}

export interface StageTiming {
  stage: string;
  duration_ms: number;
}

export interface LoadedCityPayload {
  meta: CityMeta;
  stats: CityStatsDto;
  gateways: GatewayDto[];
  water_bodies: WaterDto[];
  timings: StageTiming[];
}

export interface IngestProgress {
  stage: string;
  fraction: number;
  message: string;
}

export interface ElevationSample {
  elev_m: number;
  slope_pct: number;
  local_x: number;
  local_y: number;
}

export interface H3ZoneSummary {
  zone_idx: number;
  h3_index: string;
  center_xy: MetersXY;
  ring_xy: MetersXY[];
  residents: number;
  jobs: number;
  daily_departures: number;
  daily_arrivals: number;
}

export interface DesireLine {
  from_zone: number;
  to_zone: number;
  from_xy: MetersXY;
  to_xy: MetersXY;
  distance_m: number;
  daily_trips: number;
  am_peak_trips: number;
  pm_peak_trips: number;
}

export interface DemandPatterns {
  zones: H3ZoneSummary[];
  top_desire_lines: DesireLine[];
}

export interface LineRidershipSummary {
  line_id: number;
  name: string;
  mode: string;
  daily_boardings: number;
  peak_load_factor: number;
  denied_boardings: number;
}

export interface SimMetrics {
  total_trips: number;
  car_trips: number;
  walk_trips: number;
  bike_trips?: number;
  transit_trips: number;
  completed_car_trips: number;
  active_at_midnight: number;
  deferred_trips: number;
  point_queues: boolean;
  unreachable_trips: number;
  gridlock_releases: number;
  car_share_pct: number;
  walk_share_pct: number;
  bike_share_pct?: number;
  transit_share_pct: number;
  avg_travel_time_min: number;
  p50_travel_time_min: number;
  p90_travel_time_min: number;
  avg_car_time_min: number;
  avg_transit_time_min: number;
  avg_transit_transfers: number;
  avg_car_speed_kmh: number;
  total_vkt_km: number;
  congestion_index: number;
  denied_boardings: number;
  peak_crowding_ratio: number;
  hourly_departures: number[];
  hourly_avg_speed_kmh: number[];
  iteration_deltas: number[];
  /** Extra time of drivers compared with the fastest routes. Zero in a user equilibrium. */
  relative_gap: number;
  iteration_gaps: number[];
  /** Car trips that leave earlier or later than preferred to avoid congestion. */
  shifted_departures: number;
  line_ridership: LineRidershipSummary[];
}

export interface SimProgress {
  iteration: number;
  total_iterations: number;
  fraction: number;
  message: string;
}

export interface SimulationPayload {
  run_id: number;
  metrics: SimMetrics;
  patterns: DemandPatterns;
  timings: StageTiming[];
  agent_scale: number;
  sampled_visual_trips: number;
  required_fleet: number;
  depot_shortfall: number;
  verified_fleet: [number, number, number, number][];
  verified_validation: ValidationReport;
}

export type TransitMode = "Bus" | "Brt" | "Tram" | "Metro";
export type LockState =
  | "ExistingLocked"
  | "ExistingEditable"
  | "ManualLocked"
  | "Proposed";

export interface TransitStopDto {
  id: number;
  name: string;
  x: number;
  y: number;
  surface_elev_m: number;
  depth_m: number;
  mode: TransitMode;
  vertical_access_s: number;
}

export interface TransitLineDto {
  id: number;
  name: string;
  color: [number, number, number];
  mode: TransitMode;
  lock_state: LockState;
  locked: boolean;
  dedicated_lane: boolean;
  tsp_enabled: boolean;
  peak_headway_s: number;
  offpeak_headway_s: number;
  scheduled_runs: number;
  stop_count: number;
  length_km: number;
  one_way_time_min: number;
  peak_fleet: number;
  total_fleet: number;
  cut_and_cover_km: number;
  deep_tbm_km: number;
  max_depth_m: number;
  max_grade_pct: number;
  path_xy_depth: [number, number, number][];
  stop_ids: number[];
}

export interface DepotDto {
  id: number;
  name: string;
  mode: TransitMode;
  x: number;
  y: number;
  capacity_vehicles: number;
  land_cost_mult: number;
}

export type ValidationSeverity = "Error" | "Warning" | "Info";

export interface ValidationIssue {
  severity: ValidationSeverity;
  code: string;
  line_id: number | null;
  message: string;
}

export interface ValidationReport {
  is_feasible: boolean;
  error_count: number;
  warning_count: number;
  issues: ValidationIssue[];
}

export interface TransitNetworkSnapshotDto {
  lines: TransitLineDto[];
  stops: TransitStopDto[];
  depots: DepotDto[];
  validation: ValidationReport;
  bike_access_enabled: boolean;
  park_and_ride_enabled: boolean;
}

export interface GtfsImportDto {
  snapshot: TransitNetworkSnapshotDto;
  imported_lines: number;
  imported_stops: number;
  skipped_routes: number;
}

export interface ProfileSampleDto {
  dist_m: number;
  surface_z_m: number;
  alignment_z_m: number;
  depth_m: number;
  grade_pct: number;
  regime: string;
  under_water: boolean;
}

export interface ProfileStationDto {
  name: string;
  dist_m: number;
  surface_z_m: number;
  alignment_z_m: number;
  depth_m: number;
  vertical_access_s: number;
}

export interface LineProfileDto {
  line_id: number;
  name: string;
  mode: TransitMode;
  color: [number, number, number];
  total_length_m: number;
  max_grade_pct: number;
  max_depth_m: number;
  cut_and_cover_m: number;
  deep_tbm_m: number;
  samples: ProfileSampleDto[];
  stations: ProfileStationDto[];
}

export type IsochroneMode = "Car" | "Transit";

export interface IsochroneHex {
  h3_index: string;
  ring_xy: MetersXY[];
  travel_time_min: number;
  band: number;
}

export interface IsochroneResult {
  origin_xy: MetersXY;
  mode: IsochroneMode;
  dep_s: number;
  compute_ms: number;
  hexes: IsochroneHex[];
  pct_buildings_15m: number;
  pct_buildings_30m: number;
  pct_buildings_45m: number;
}

export type EditorTool =
  | "inspect"
  | "draw_metro"
  | "draw_tram"
  | "draw_brt"
  | "draw_bus"
  | "place_depot"
  | "isochrone"
  | "brush_demand";

export type RoadColorMode = "roadClass" | "grade" | "congestion" | "delta";
export type H3MetricMode = "residents" | "jobs" | "balance";
export type DemandBrushKind = "residents" | "jobs" | "mixed";

export interface DemandBrushSpec {
  center: MetersXY;
  radius_m: number;
  residents_multiplier: number;
  jobs_multiplier: number;
  added_residents: number;
  added_jobs: number;
}

export interface DemandBrushEntry {
  id: number;
  label: string;
  kind: DemandBrushKind;
  brush: DemandBrushSpec;
}

// Stage 4: Economics, Lock & Optimize Pareto Front, A/B Scenario Diff
export interface EconParamsRequest {
  realistic_budget: boolean;
  max_capex_m: number;
  max_annual_opex_m: number;
  horizon_years: number;
  discount_rate: number;
  fare_per_boarding_usd: number;
  include_farebox_revenue: boolean;
}

export interface LineEconBreakdown {
  line_id: number;
  name: string;
  mode: TransitMode;
  is_existing: boolean;
  length_km: number;
  total_fleet: number;
  infra_capex_m: number;
  station_capex_m: number;
  fleet_capex_m: number;
  total_capex_m: number;
  annual_veh_km: number;
  annual_opex_m: number;
  annual_co2_tons: number;
}

export interface EconomicsSummary {
  horizon_years: number;
  discount_rate: number;
  capex_infra_m: number;
  capex_stations_m: number;
  capex_fleet_m: number;
  capex_depots_m: number;
  capex_total_m: number;
  annual_opex_m: number;
  annual_farebox_m: number;
  net_annual_subsidy_m: number;
  npv_gross_cost_m: number;
  npv_net_cost_m: number;
  cost_per_boarding_usd: number;
  farebox_recovery_ratio: number;
  annual_transit_co2_tons: number;
  annual_co2_saved_tons: number;
  within_budget: boolean;
  capex_utilization_pct: number;
  opex_utilization_pct: number;
  lines: LineEconBreakdown[];
}

export interface ObjectiveWeights {
  travel_time: number;
  transit_share: number;
  npv_cost: number;
  equity_p90: number;
  co2_reduction: number;
}

export interface PreviewLineDto {
  name: string;
  mode: TransitMode;
  color: [number, number, number];
  path_xy: [number, number][];
}

export interface OptimizerProgress {
  iteration: number;
  total_iterations: number;
  evaluated_candidates: number;
  pareto_size: number;
  best_score: number;
  fraction: number;
  message: string;
  preview_lines?: PreviewLineDto[] | null;
}

export interface FastEvalMetrics {
  total_trips: number;
  transit_riders: number;
  served_transit_riders: number;
  daily_boardings: number;
  car_share_pct: number;
  walk_share_pct: number;
  bike_share_pct?: number;
  transit_share_pct: number;
  avg_travel_time_min: number;
  p90_travel_time_min: number;
  avg_transit_transfers: number;
  peak_crowding_ratio: number;
  denied_boardings: number;
  car_vkt_km: number;
  car_vkt_saved_km: number;
  eval_ms: number;
  line_ridership: LineRidershipSummary[];
}

/** Result of a simulated day compared with the day without transit. */
export interface SimulatedOutcome {
  transit_share_pct: number;
  car_share_pct: number;
  avg_time_change_min: number;
  p90_time_change_min: number;
  car_vkt_change_km: number;
  avg_car_speed_kmh: number;
  peak_crowding_ratio: number;
  denied_boardings: number;
  relative_gap: number;
  economics: EconomicsSummary;
}

export interface ParetoAlternativeDto {
  id: number;
  label: string;
  summary: string;
  score: number;
  is_feasible: boolean;
  within_budget: boolean;
  line_count: number;
  depot_count: number;
  mode_counts: [number, number, number, number];
  fast_metrics: FastEvalMetrics;
  economics: EconomicsSummary;
  validation: ValidationReport;
  simulated: SimulatedOutcome | null;
}

export interface OptimizationPayloadDto {
  used_simulated_roads: boolean;
  run_id: number;
  policy_name?: string | null;
  evaluated_candidates: number;
  feasible_candidates: number;
  duration_ms: number;
  baseline_avg_time_min: number;
  baseline_car_vkt_km: number;
  alternatives: ParetoAlternativeDto[];
}

export interface ApplyParetoPayloadDto {
  snapshot: TransitNetworkSnapshotDto;
  economics: EconomicsSummary;
}

export interface ScenarioDiff {
  baseline_name: string;
  candidate_name: string;
  matched_trips: number;
  model_changed: boolean;
  delta_avg_travel_time_min: number | null;
  delta_p90_travel_time_min: number | null;
  delta_transit_share_pct: number;
  delta_car_share_pct: number;
  delta_car_vkt_km: number;
  delta_congestion_pct: number;
  delta_capex_m: number;
  delta_annual_opex_m: number;
  delta_npv_net_m: number;
  delta_annual_co2_saved_tons: number;
  demand_changed?: boolean;
}

// Stage 5: RL Neural Policy Plug-in (.onnx / .json)
export interface PolicySummary {
  name: string;
  format: string;
  obs_dim: number;
  action_dim: number;
  layer_dims: number[];
  total_params: number;
}

// Phase 3: City X-Ray — Select-Link Analysis & Agent Tour Inspector
export interface SelectLinkEdgeDto {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
  flow_veh: number;
  norm_flow: number;
}

export interface SelectLinkOdDto {
  from_xy: [number, number];
  to_xy: [number, number];
  daily_vehicles: number;
}

export interface SelectLinkResultDto {
  edge_id: number;
  road_class: string;
  click_xy: [number, number];
  edge_length_m: number;
  daily_vehicles: number;
  peak_congestion_ratio: number;
  compute_ms: number;
  bundle_edges: SelectLinkEdgeDto[];
  top_od_pairs: SelectLinkOdDto[];
  suggested_corridor_lonlat: [number, number][];
}

export interface AgentLegDto {
  trip_id: number;
  purpose: string;
  departure_s: number;
  duration_min: number;
  mode: string;
  origin_xy: [number, number];
  dest_xy: [number, number];
  distance_km: number;
}

export interface AgentTourDto {
  agent_id: number;
  selected_trip_id: number;
  primary_mode: string;
  total_daily_travel_min: number;
  legs: AgentLegDto[];
}
