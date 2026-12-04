export interface LonLat {
  lon: number;
  lat: number;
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

export type RoadColorMode = "roadClass" | "grade";
