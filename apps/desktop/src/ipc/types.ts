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
  avg_car_speed_kmh: number;
  total_vkt_km: number;
  congestion_index: number;
  hourly_departures: number[];
  hourly_avg_speed_kmh: number[];
  iteration_deltas: number[];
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

export type RoadColorMode = "roadClass" | "grade" | "congestion";
export type H3MetricMode = "residents" | "jobs";
