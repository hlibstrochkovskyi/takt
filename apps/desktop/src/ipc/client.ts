import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { downloadDir, join } from "@tauri-apps/api/path";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  decodeEdgeLoadsBinary,
  decodeRoadsBinary,
  decodeTrajectoriesBinary,
  type DecodedEdgeLoads,
  type DecodedRoadBuffers,
  type DecodedTrajectories,
} from "./binary";
import type {
  AgentTourDto,
  ApplyParetoPayloadDto,
  BBox,
  CachedCitySummary,
  DemandBrushEntry,
  DemandBrushKind,
  EconParamsRequest,
  EconomicsSummary,
  ElevationSample,
  GtfsImportDto,
  IngestProgress,
  IsochroneMode,
  IsochroneResult,
  LineProfileDto,
  LoadedCityPayload,
  ObjectiveWeights,
  OptimizationPayloadDto,
  OptimizerProgress,
  PolicySummary,
  ScenarioDiff,
  SelectLinkResultDto,
  SimProgress,
  SimulationPayload,
  TransitMode,
  TransitNetworkSnapshotDto,
} from "./types";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function listCities(): Promise<CachedCitySummary[]> {
  return invoke<CachedCitySummary[]>("list_cities");
}

export async function loadDemoCity(): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("load_demo_city");
}

export async function loadCity(cityId: string): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("load_city", { cityId });
}

export async function deleteCity(cityId: string): Promise<void> {
  return invoke<void>("delete_city", { cityId });
}

export async function cancelIngest(): Promise<void> {
  return invoke<void>("cancel_ingest");
}

export async function fetchCityBbox(params: {
  name: string;
  bbox: BBox;
  fetchDem: boolean;
  includeBuildings: boolean;
}): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("fetch_city_bbox", {
    req: {
      name: params.name,
      min_lon: params.bbox.min_lon,
      min_lat: params.bbox.min_lat,
      max_lon: params.bbox.max_lon,
      max_lat: params.bbox.max_lat,
      fetch_dem: params.fetchDem,
      include_buildings: params.includeBuildings,
    },
  });
}

export async function importCityPbf(params: {
  name: string;
  pbfPath: string;
  bbox: BBox;
  fetchDem: boolean;
}): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("import_city_pbf", {
    req: {
      name: params.name,
      pbf_path: params.pbfPath,
      min_lon: params.bbox.min_lon,
      min_lat: params.bbox.min_lat,
      max_lon: params.bbox.max_lon,
      max_lat: params.bbox.max_lat,
      fetch_dem: params.fetchDem,
    },
  });
}

export async function getRoadsBinary(): Promise<DecodedRoadBuffers> {
  const raw = await invoke<ArrayBuffer>("get_roads_bin");
  return decodeRoadsBinary(raw);
}

/** Zone that cars pay to enter. It lies around the city centre unless a point is given. */
interface CordonParams {
  cordonEnabled: boolean;
  cordonRadiusM: number;
  cordonTollUsd: number;
  cordonLon?: number | null;
  cordonLat?: number | null;
}

function cordonRequest(cordon: CordonParams) {
  return {
    cordon_enabled: cordon.cordonEnabled,
    cordon_lon: cordon.cordonLon ?? null,
    cordon_lat: cordon.cordonLat ?? null,
    cordon_radius_m: cordon.cordonRadiusM,
    cordon_toll_usd: cordon.cordonTollUsd,
  };
}

export async function runSimulation(params: CordonParams & {
  population: number;
  equilibriumIters: number;
  pointQueues: boolean;
  externalCommuterShare: number;
  seed: number;
  maxVisualTrips: number;
  transitFareUsd: number;
}): Promise<SimulationPayload> {
  return invoke<SimulationPayload>("run_simulation", {
    req: {
      population: params.population,
      equilibrium_iters: params.equilibriumIters,
      point_queues: params.pointQueues,
      external_commuter_share: params.externalCommuterShare,
      seed: params.seed,
      max_visual_trips: params.maxVisualTrips,
      transit_fare_usd: params.transitFareUsd,
      ...cordonRequest(params),
    },
  });
}

export async function cancelSimulation(): Promise<void> {
  return invoke<void>("cancel_simulation");
}

export async function getEdgeLoadsBinary(runId?: number): Promise<DecodedEdgeLoads> {
  const raw = await invoke<ArrayBuffer>("get_edge_loads_bin", { runId: runId ?? null });
  return decodeEdgeLoadsBinary(raw);
}

export async function getTrajectoriesBinary(runId?: number): Promise<DecodedTrajectories> {
  const raw = await invoke<ArrayBuffer>("get_trajectories_bin", { runId: runId ?? null });
  return decodeTrajectoriesBinary(raw);
}

export async function sampleElevation(
  lon: number,
  lat: number,
): Promise<ElevationSample | null> {
  return invoke<ElevationSample | null>("sample_elevation", { lon, lat });
}

export async function pickPbfFile(): Promise<string | null> {
  const res = await open({
    multiple: false,
    title: "Select OpenStreetMap .osm.pbf extract",
    filters: [{ name: "OSM PBF", extensions: ["pbf"] }],
  });
  return typeof res === "string" ? res : null;
}

export async function pickGtfsFile(): Promise<string | null> {
  const res = await open({
    multiple: false,
    title: "Select GTFS Static .zip feed",
    filters: [{ name: "GTFS ZIP", extensions: ["zip"] }],
  });
  return typeof res === "string" ? res : null;
}

export async function getTransitNetwork(): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("get_transit_network");
}

export async function addTransitLine(params: {
  name: string;
  mode: TransitMode;
  waypointsLonLat: [number, number][];
  dedicatedLane: boolean;
  tspEnabled: boolean;
  locked: boolean;
  peakHeadwayS?: number;
}): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("add_transit_line", {
    req: {
      name: params.name,
      mode: params.mode,
      waypoints_lonlat: params.waypointsLonLat,
      dedicated_lane: params.dedicatedLane,
      tsp_enabled: params.tspEnabled,
      locked: params.locked,
      peak_headway_s: params.peakHeadwayS ?? null,
    },
  });
}

export async function updateTransitLine(params: {
  lineId: number;
  locked?: boolean;
  dedicatedLane?: boolean;
  tspEnabled?: boolean;
  peakHeadwayS?: number;
  offpeakHeadwayS?: number;
  name?: string;
}): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("update_transit_line", {
    req: {
      line_id: params.lineId,
      locked: params.locked ?? null,
      dedicated_lane: params.dedicatedLane ?? null,
      tsp_enabled: params.tspEnabled ?? null,
      peak_headway_s: params.peakHeadwayS ?? null,
      offpeak_headway_s: params.offpeakHeadwayS ?? null,
      name: params.name ?? null,
    },
  });
}

export async function deleteTransitLine(
  lineId: number,
): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("delete_transit_line", { lineId });
}

export async function addDepot(params: {
  name: string;
  mode: TransitMode;
  lon: number;
  lat: number;
  capacityVehicles: number;
}): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("add_depot", {
    req: {
      name: params.name,
      mode: params.mode,
      lon: params.lon,
      lat: params.lat,
      capacity_vehicles: params.capacityVehicles,
    },
  });
}

export async function deleteDepot(
  depotId: number,
): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("delete_depot", { depotId });
}

export async function clearTransit(): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("clear_transit");
}

export async function importGtfsZip(path: string): Promise<GtfsImportDto> {
  return invoke<GtfsImportDto>("import_gtfs_cmd", { path });
}

export async function importOsmTransit(): Promise<GtfsImportDto> {
  return invoke<GtfsImportDto>("import_osm_transit_cmd");
}

export async function setTransitAccessOptions(
  bikeAccessEnabled: boolean,
  parkAndRideEnabled: boolean,
): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("set_transit_access_options", {
    bikeAccessEnabled,
    parkAndRideEnabled,
  });
}

export async function getLineVerticalProfile(
  lineId: number,
): Promise<LineProfileDto | null> {
  return invoke<LineProfileDto | null>("get_line_vertical_profile", { lineId });
}

export async function computeIsochrone(params: {
  lon: number;
  lat: number;
  depS: number;
  mode: IsochroneMode;
}): Promise<IsochroneResult> {
  return invoke<IsochroneResult>("compute_isochrone_cmd", {
    lon: params.lon,
    lat: params.lat,
    depS: params.depS,
    mode: params.mode,
  });
}

export async function onIngestProgress(
  handler: (progress: IngestProgress) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return () => {};
  return listen<IngestProgress>("ingest:progress", (ev) => handler(ev.payload));
}

export async function onSimProgress(
  handler: (progress: SimProgress) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return () => {};
  return listen<SimProgress>("sim:progress", (ev) => handler(ev.payload));
}

export async function onOptProgress(
  handler: (progress: OptimizerProgress) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return () => {};
  return listen<OptimizerProgress>("opt:progress", (ev) => handler(ev.payload));
}

export async function evaluateTransitEconomics(
  req: EconParamsRequest,
): Promise<EconomicsSummary> {
  return invoke<EconomicsSummary>("evaluate_transit_economics", { req });
}

export async function runOptimizer(params: CordonParams & {
  population: number;
  externalCommuterShare: number;
  econ: EconParamsRequest;
  weights: ObjectiveWeights;
  allowedModes: TransitMode[];
  maxNewLines: number;
  maxIterations: number;
  pointQueues: boolean;
  equilibriumIters: number;
  paretoCount: number;
  seed: number;
  useRlPolicy: boolean;
  /** Simulate a full day with every proposal. */
  verify: boolean;
}): Promise<OptimizationPayloadDto> {
  return invoke<OptimizationPayloadDto>("run_optimizer_cmd", {
    req: {
      population: params.population,
      external_commuter_share: params.externalCommuterShare,
      econ: params.econ,
      weights: params.weights,
      allowed_modes: params.allowedModes,
      max_new_lines: params.maxNewLines,
      max_iterations: params.maxIterations,
      point_queues: params.pointQueues,
      equilibrium_iters: params.equilibriumIters,
      pareto_count: params.paretoCount,
      seed: params.seed,
      use_rl_policy: params.useRlPolicy,
      verify: params.verify,
      ...cordonRequest(params),
    },
  });
}

export async function cancelOptimizer(): Promise<void> {
  return invoke<void>("cancel_optimizer");
}

export async function applyParetoSolution(
  solutionId: number,
): Promise<ApplyParetoPayloadDto> {
  return invoke<ApplyParetoPayloadDto>("apply_pareto_solution", { solutionId });
}

export async function restorePreOptimizerNetwork(): Promise<TransitNetworkSnapshotDto> {
  return invoke<TransitNetworkSnapshotDto>("restore_pre_optimizer_network");
}

export async function pinScenarioBaseline(
  name: string,
  req: EconParamsRequest,
): Promise<string> {
  return invoke<string>("pin_scenario_baseline", { name, req });
}

export async function clearScenarioBaseline(): Promise<void> {
  return invoke<void>("clear_scenario_baseline");
}

export async function getScenarioDiff(
  req: EconParamsRequest,
): Promise<ScenarioDiff | null> {
  return invoke<ScenarioDiff | null>("get_scenario_diff", { req });
}

export async function pickPolicyFile(): Promise<string | null> {
  const res = await open({
    multiple: false,
    title: "Select trained RL Policy (.onnx or .json)",
    filters: [{ name: "RL Policy", extensions: ["onnx", "json"] }],
  });
  return typeof res === "string" ? res : null;
}

export async function loadRlPolicy(path: string): Promise<PolicySummary> {
  return invoke<PolicySummary>("load_rl_policy", { path });
}

export async function clearRlPolicy(): Promise<void> {
  return invoke<void>("clear_rl_policy");
}

export async function getRlPolicyStatus(): Promise<PolicySummary | null> {
  return invoke<PolicySummary | null>("get_rl_policy_status");
}

export async function listDemandBrushes(): Promise<DemandBrushEntry[]> {
  return invoke<DemandBrushEntry[]>("list_demand_brushes");
}

export async function addDemandBrush(params: {
  lon: number;
  lat: number;
  radiusM: number;
  kind: DemandBrushKind;
  intensity: number;
}): Promise<DemandBrushEntry[]> {
  return invoke<DemandBrushEntry[]>("add_demand_brush", {
    req: {
      lon: params.lon,
      lat: params.lat,
      radius_m: params.radiusM,
      kind: params.kind,
      intensity: params.intensity,
    },
  });
}

export async function clearDemandBrushes(): Promise<void> {
  return invoke<void>("clear_demand_brushes");
}

export async function selectLinkAnalysis(
  lon: number,
  lat: number,
): Promise<SelectLinkResultDto | null> {
  return invoke<SelectLinkResultDto | null>("select_link_analysis", { lon, lat });
}

export async function inspectAgent(tripId: number): Promise<AgentTourDto | null> {
  return invoke<AgentTourDto | null>("inspect_agent", { tripId });
}

export async function saveHtmlReportDialog(
  defaultFilename: string,
  html: string,
): Promise<boolean> {
  let defaultPath = defaultFilename;
  try {
    const dl = await downloadDir();
    if (dl) {
      defaultPath = await join(dl, defaultFilename);
    }
  } catch {
    // Fallback to bare filename if downloadDir is unavailable on this platform
  }
  const path = await save({
    defaultPath,
    title: "Save Takt Case Study Report",
    filters: [{ name: "HTML Report", extensions: ["html"] }],
  });
  if (!path) return false;
  await invoke<void>("save_html_report", { path, html });
  return true;
}
