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
  transit_trips: number;
  completed_car_trips: number;
  active_at_midnight: number;
  unreachable_trips: number;
  gridlock_releases: number;
  car_share_pct: number;
  walk_share_pct: number;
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
  line_ridership: LineRidershipSummary[];
}

export interface SimProgress {
  iteration: number;
  total_iterations: number;
  fraction: number;
  message: string;
}

export interface SimulationPayload {
  metrics: SimMetrics;
  patterns: DemandPatterns;
  timings: StageTiming[];
  agent_scale: number;
  sampled_visual_trips: number;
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
  | "isochrone";

export type RoadColorMode = "roadClass" | "grade" | "congestion";
export type H3MetricMode = "residents" | "jobs";
