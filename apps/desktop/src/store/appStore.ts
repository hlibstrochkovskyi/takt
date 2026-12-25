import { create } from "zustand";
import {
  findTrajectorySlot,
  type DecodedEdgeLoads,
  type DecodedRoadBuffers,
  type DecodedTrajectories,
} from "../ipc/binary";
import * as api from "../ipc/client";
import type {
  AgentTourDto,
  BBox,
  CachedCitySummary,
  DemandBrushEntry,
  DemandBrushKind,
  EconParamsRequest,
  EconomicsSummary,
  EditorTool,
  ElevationSample,
  H3MetricMode,
  IngestProgress,
  IsochroneMode,
  IsochroneResult,
  LineProfileDto,
  LoadedCityPayload,
  ObjectiveWeights,
  OptimizationPayloadDto,
  OptimizerProgress,
  PolicySummary,
  PreviewLineDto,
  RoadColorMode,
  ScenarioDiff,
  SelectLinkResultDto,
  SimProgress,
  SimulationPayload,
  TransitMode,
  TransitNetworkSnapshotDto,
  TransitStopDto,
} from "../ipc/types";
import { buildTaktCaseStudyHtml, triggerHtmlDownload } from "../utils/exportReport";

export interface LayerVisibility {
  roads: boolean;
  buildings3d: boolean;
  gateways: boolean;
  water: boolean;
  xray: boolean;
  agents: boolean;
  h3Hexes: boolean;
  desireLines: boolean;
  transit: boolean;
  isochrone: boolean;
}

export interface HoverInfo extends ElevationSample {
  lon: number;
  lat: number;
}

export interface SimRunProvenance {
  runId: number;
  population: number;
  cordonEnabled: boolean;
  cordonTollUsd: number;
  cordonRadiusM: number;
  brushCount: number;
  transitSnapshot: TransitNetworkSnapshotDto | null;
}

/** Commuters from outside the city, as a share of its residents. */
const EXTERNAL_COMMUTER_SHARE = 0.14;
/** The same seed for all runs, so that the optimizer can use the simulated day. */
const SEED = 42;

let xraySeqCounter = 0;
let isoSeqCounter = 0;
let baselineSeqCounter = 0;

interface AppStoreState {
  cachedCities: CachedCitySummary[];
  activeCity: LoadedCityPayload | null;
  roadBuffers: DecodedRoadBuffers | null;

  // Stage 2: Demand & 24h Simulation state
  simResult: SimulationPayload | null;
  simRunProvenance: SimRunProvenance | null;
  simInputEpoch: number;
  edgeLoads: DecodedEdgeLoads | null;
  baselineEdgeLoads: DecodedEdgeLoads | null;
  trajectories: DecodedTrajectories | null;
  isSimulating: boolean;
  simProgress: SimProgress | null;
  simPopulation: number;
  simIters: number;
  pointQueues: boolean;
  setPointQueues: (enabled: boolean) => void;
  maxVisualTrips: number;
  simTimeSec: number;
  isPlaying: boolean;
  playbackSpeed: number;
  h3Metric: H3MetricMode;
  demandBrushes: DemandBrushEntry[];
  demandBrushKind: DemandBrushKind;
  demandBrushRadiusM: number;
  demandBrushIntensity: number;

  // Stage 3: Public Transit, Interactive Drafting, Cross-Section & Isochrones
  editorTool: EditorTool;
  draftWaypoints: [number, number][];
  draftDedicatedLane: boolean;
  draftTspEnabled: boolean;
  draftLocked: boolean;
  depotMode: TransitMode;
  transitSnapshot: TransitNetworkSnapshotDto | null;
  selectedLineId: number | null;
  selectedLineProfile: LineProfileDto | null;
  isochroneMode: IsochroneMode;
  isochroneResult: IsochroneResult | null;
  isochroneOriginLonLat: [number, number] | null;
  isochroneDepS: number | null;
  gtfsStatusMessage: string | null;

  // Stage 4: Economics (CAPEX/OPEX/NPV), Lock & Optimize Pareto Front, A/B Scenario Diff
  econParams: EconParamsRequest;
  economicsSummary: EconomicsSummary | null;
  economicsSummaryRunId: number | null;
  optimizerOpen: boolean;
  optAllowedModes: TransitMode[];
  optMaxNewLines: number;
  optIterations: number;
  /** Simulate a full day with every proposal of the optimizer. */
  optVerify: boolean;
  optWeights: ObjectiveWeights;
  isOptimizing: boolean;
  optProgress: OptimizerProgress | null;
  optPreviewLines: PreviewLineDto[];
  optResult: OptimizationPayloadDto | null;
  optInputEpoch: number;
  optStale: boolean;
  appliedParetoId: number | null;
  pinnedBaselineName: string | null;
  userClearedBaseline: boolean;
  scenarioDiff: ScenarioDiff | null;
  cordonEnabled: boolean;
  cordonRadiusM: number;
  cordonTollUsd: number;

  // Stage 5: RL Neural Policy Plug-in (.onnx / .json)
  loadedPolicy: PolicySummary | null;
  useRlPolicy: boolean;

  // Phase 3: City X-Ray (Select-Link Analysis, Station Inspector, Agent Tour & Follow Camera)
  selectLinkResult: SelectLinkResultDto | null;
  inspectedStop: TransitStopDto | null;
  inspectedAgent: AgentTourDto | null;
  followAgent: boolean;

  // UX & Layout ergonomics
  isBrowserPreview: boolean;
  leftPanelOpen: boolean;
  rightPanelOpen: boolean;
  simStale: boolean;
  draftBbox: BBox | null;
  mapCenter: { lon: number; lat: number };
  hoveredEntity: {
    title: string;
    subtitle: string;
    detail?: string;
    x: number;
    y: number;
  } | null;

  selectionMode: boolean;
  selectedBbox: BBox | null;
  cityNameInput: string;
  cityNameManual: boolean;
  fetchDem: boolean;
  includeBuildings: boolean;

  isIngesting: boolean;
  ingestProgress: IngestProgress | null;
  error: string | null;

  colorMode: RoadColorMode;
  layers: LayerVisibility;
  hoverInfo: HoverInfo | null;
  cameraJumpTarget: {
    lon: number;
    lat: number;
    zoom: number;
    nonce: number;
    smooth?: boolean;
  } | null;

  refreshCities: () => Promise<void>;
  loadInstantDemoCity: () => Promise<void>;
  loadCachedCity: (cityId: string) => Promise<void>;
  deleteCachedCity: (cityId: string) => Promise<void>;
  runOverpassIngest: () => Promise<void>;
  runPbfIngest: () => Promise<void>;
  cancelCurrentIngest: () => Promise<void>;
  selectCurrentViewportBox: (halfKm?: number) => void;
  setLeftPanelOpen: (open: boolean) => void;
  setRightPanelOpen: (open: boolean) => void;
  setDraftBbox: (bbox: BBox | null) => void;
  setMapCenter: (lon: number, lat: number) => void;
  setHoveredEntity: (
    entity: { title: string; subtitle: string; detail?: string; x: number; y: number } | null,
  ) => void;

  run24hSimulation: () => Promise<void>;
  cancelCurrentSimulation: () => Promise<void>;
  setSimPopulation: (pop: number) => void;
  setSimIters: (iters: number) => void;
  setMaxVisualTrips: (n: number) => void;
  setSimProgress: (p: SimProgress | null) => void;
  setSimTimeSec: (t: number) => void;
  setIsPlaying: (playing: boolean) => void;
  setPlaybackSpeed: (speed: number) => void;
  setH3Metric: (m: H3MetricMode) => void;
  toggleDemandView: () => void;
  setDemandBrushKind: (k: DemandBrushKind) => void;
  setDemandBrushRadiusM: (r: number) => void;
  setDemandBrushIntensity: (v: number) => void;
  placeDemandBrushAt: (lon: number, lat: number) => Promise<void>;
  clearAllDemandBrushes: () => Promise<void>;

  setEditorTool: (tool: EditorTool) => void;
  addDraftWaypoint: (lon: number, lat: number) => void;
  undoDraftWaypoint: () => void;
  clearDraftWaypoints: () => void;
  setDraftDedicatedLane: (v: boolean) => void;
  setDraftTspEnabled: (v: boolean) => void;
  setDraftLocked: (v: boolean) => void;
  setDepotMode: (mode: TransitMode) => void;
  commitDraftLine: () => Promise<void>;
  placeDepotAt: (lon: number, lat: number) => Promise<void>;
  toggleLineLock: (lineId: number, locked: boolean) => Promise<void>;
  updateLineHeadway: (lineId: number, peakHeadwayS: number) => Promise<void>;
  toggleLineDedicated: (lineId: number, dedicated: boolean) => Promise<void>;
  removeTransitLine: (lineId: number) => Promise<void>;
  removeDepot: (depotId: number) => Promise<void>;
  clearTransitNetwork: () => Promise<void>;
  isImportingOsm: boolean;
  bikeAccessEnabled: boolean;
  parkAndRideEnabled: boolean;
  importGtfs: () => Promise<void>;
  importOsmTransit: () => Promise<void>;
  setTransitAccess: (patch: { bike?: boolean; pnr?: boolean }) => Promise<void>;
  selectLineForProfile: (lineId: number | null) => Promise<void>;
  setIsochroneMode: (mode: IsochroneMode) => Promise<void>;
  setIsochroneDepS: (depS: number) => Promise<void>;
  computeIsochroneAt: (lon: number, lat: number, depSOverride?: number) => Promise<void>;
  clearIsochrone: () => void;

  setOptimizerOpen: (open: boolean) => void;
  updateEconParams: (patch: Partial<EconParamsRequest>) => void;
  toggleOptMode: (mode: TransitMode) => void;
  setOptMaxNewLines: (n: number) => void;
  setOptIterations: (n: number) => void;
  setOptVerify: (on: boolean) => void;
  setOptWeight: (key: keyof ObjectiveWeights, val: number) => void;
  setOptProgress: (p: OptimizerProgress | null) => void;
  setCordonEnabled: (v: boolean) => void;
  setCordonRadiusM: (r: number) => void;
  setCordonTollUsd: (toll: number) => void;
  refreshEconomics: () => Promise<void>;
  runLockAndOptimize: () => Promise<void>;
  cancelCurrentOptimizer: () => Promise<void>;
  applyParetoAlt: (solutionId: number) => Promise<void>;
  restorePreOptimizerNetwork: () => Promise<void>;
  pinCurrentAsBaselineA: () => Promise<void>;
  clearBaselineA: () => Promise<void>;
  refreshScenarioDiff: () => Promise<void>;

  loadPolicyFromDisk: () => Promise<void>;
  unloadPolicy: () => Promise<void>;
  hydrateRlPolicyStatus: () => Promise<void>;
  setUseRlPolicy: (use: boolean) => void;

  runSelectLinkAt: (lon: number, lat: number) => Promise<void>;
  clearSelectLink: () => void;
  buildLineFromSelectLink: (mode: TransitMode) => Promise<void>;
  inspectTransitStop: (stop: TransitStopDto | null) => void;
  inspectAgentByTripId: (tripId: number) => Promise<void>;
  selectAgentLeg: (tripId: number, departureS: number) => void;
  clearInspectedAgent: () => void;
  setFollowAgent: (v: boolean) => void;
  exportCaseStudyReport: () => Promise<void>;

  setSelectionMode: (active: boolean) => void;
  setSelectedBbox: (bbox: BBox | null) => void;
  setCityNameInput: (name: string) => void;
  setFetchDem: (v: boolean) => void;
  setIncludeBuildings: (v: boolean) => void;
  setIngestProgress: (p: IngestProgress | null) => void;
  setColorMode: (mode: RoadColorMode) => void;
  toggleLayer: (key: keyof LayerVisibility) => void;
  setHoverInfo: (info: HoverInfo | null) => void;
  clearError: () => void;
  jumpTo: (lon: number, lat: number, zoom?: number) => void;
  flyToPlace: (lon: number, lat: number, zoom: number, label?: string) => void;
}

let transitAccessSeqCounter = 0;
let accessWrites = Promise.resolve();

export function estimateBboxAreaKm2(b: BBox): number {
  const midLatRad = (((b.min_lat + b.max_lat) * 0.5) * Math.PI) / 180;
  const kmLat = (b.max_lat - b.min_lat) * 111.132;
  const kmLon = (b.max_lon - b.min_lon) * 111.32 * Math.cos(midLatRad);
  return Math.max(0, kmLat * kmLon);
}

export const useAppStore = create<AppStoreState>((set, get) => ({
  cachedCities: [],
  activeCity: null,
  roadBuffers: null,

  simResult: null,
  simRunProvenance: null,
  simInputEpoch: 0,
  edgeLoads: null,
  baselineEdgeLoads: null,
  trajectories: null,
  isSimulating: false,
  simProgress: null,
  simPopulation: 60_000,
  simIters: 5,
  pointQueues: true,
  maxVisualTrips: 32_000,
  simTimeSec: 8 * 3600, // Start timeline at 08:00 AM Peak
  isPlaying: false,
  playbackSpeed: 120,
  h3Metric: "balance",
  demandBrushes: [],
  demandBrushKind: "residents",
  demandBrushRadiusM: 450,
  demandBrushIntensity: 2.0,

  editorTool: "inspect",
  draftWaypoints: [],
  draftDedicatedLane: true,
  draftTspEnabled: true,
  draftLocked: false,
  depotMode: "Metro",
  transitSnapshot: null,
  selectedLineId: null,
  selectedLineProfile: null,
  isochroneMode: "Transit",
  isochroneResult: null,
  isochroneOriginLonLat: null,
  isochroneDepS: null,
  gtfsStatusMessage: null,

  econParams: {
    realistic_budget: false,
    max_capex_m: 600,
    max_annual_opex_m: 45,
    horizon_years: 25,
    discount_rate: 0.04,
    fare_per_boarding_usd: 1.75,
    include_farebox_revenue: true,
  },
  economicsSummary: null,
  economicsSummaryRunId: null,
  optimizerOpen: false,
  optAllowedModes: ["Bus", "Brt", "Tram", "Metro"],
  optMaxNewLines: 10,
  optIterations: 48,
  optVerify: true,
  isImportingOsm: false,
  bikeAccessEnabled: false,
  parkAndRideEnabled: false,
  optWeights: {
    travel_time: 0.3,
    transit_share: 0.25,
    npv_cost: 0.2,
    equity_p90: 0.15,
    co2_reduction: 0.1,
  },
  isOptimizing: false,
  optProgress: null,
  optPreviewLines: [],
  optResult: null,
  optInputEpoch: 0,
  optStale: false,
  appliedParetoId: null,
  pinnedBaselineName: null,
  userClearedBaseline: false,
  scenarioDiff: null,
  cordonEnabled: false,
  cordonRadiusM: 1200,
  cordonTollUsd: 8.0,

  loadedPolicy: null,
  useRlPolicy: true,

  selectLinkResult: null,
  inspectedStop: null,
  inspectedAgent: null,
  followAgent: false,

  isBrowserPreview: !api.isTauriRuntime(),
  leftPanelOpen: true,
  rightPanelOpen: true,
  simStale: false,
  draftBbox: null,
  mapCenter: { lon: 14.42076, lat: 50.08804 },
  hoveredEntity: null,

  selectionMode: false,
  selectedBbox: null,
  cityNameInput: "Selected Zone",
  cityNameManual: false,
  fetchDem: true,
  includeBuildings: true,

  isIngesting: false,
  ingestProgress: null,
  error: null,

  colorMode: "roadClass",
  layers: {
    roads: true,
    buildings3d: true,
    gateways: true,
    water: true,
    xray: false,
    agents: true,
    h3Hexes: false,
    desireLines: false,
    transit: true,
    isochrone: true,
  },
  hoverInfo: null,
  cameraJumpTarget: null,

  refreshCities: async () => {
    if (!api.isTauriRuntime()) {
      set({ isBrowserPreview: true, cachedCities: [] });
      return;
    }
    try {
      const cities = await api.listCities();
      set({ isBrowserPreview: false, cachedCities: cities });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  loadInstantDemoCity: async () => {
    if (!api.isTauriRuntime()) {
      set({
        error: "Desktop Rust engine unavailable in pure browser preview. Launch with `npm run tauri dev`.",
      });
      return;
    }
    set({
      error: null,
      isIngesting: true,
      ingestProgress: {
        stage: "Preparing",
        fraction: 0.4,
        message: "Synthesizing Demo River & Hills city...",
      },
    });
    try {
      const payload = await api.loadDemoCity();
      const [roadBuffers, transitSnapshot] = await Promise.all([
        api.getRoadsBinary(),
        api.getTransitNetwork(),
      ]);
      const c = payload.meta.bbox;
      set({
        activeCity: payload,
        roadBuffers,
        transitSnapshot,
        selectedLineId: null,
        selectedLineProfile: null,
        draftWaypoints: [],
        editorTool: "inspect",
        isochroneResult: null,
        isochroneOriginLonLat: null,
        isochroneDepS: null,
        selectLinkResult: null,
        inspectedStop: null,
        inspectedAgent: null,
        followAgent: false,
        gtfsStatusMessage: null,
        economicsSummary: null,
  economicsSummaryRunId: null,
        isOptimizing: false,
        optProgress: null,
        optPreviewLines: [],
        optResult: null,
        optStale: false,
        appliedParetoId: null,
        cityNameManual: false,
        pinnedBaselineName: null,
        userClearedBaseline: false,
        scenarioDiff: null,
        simResult: null,
        simRunProvenance: null,
        simStale: false,
        simPopulation: payload.stats.estimated_population || 60_000,
        optMaxNewLines: Math.max(
          6,
          Math.min(20, Math.round(Math.sqrt(Math.max(1, payload.meta.area_km2)) * 2.1)),
        ),
        bikeAccessEnabled: transitSnapshot.bike_access_enabled,
        parkAndRideEnabled: transitSnapshot.park_and_ride_enabled,
        demandBrushes: [],
        edgeLoads: null,
        baselineEdgeLoads: null,
        trajectories: null,
        isPlaying: false,
        colorMode: "grade",
        selectedBbox: c,
        draftBbox: null,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
        cameraJumpTarget: {
          lon: (c.min_lon + c.max_lon) * 0.5,
          lat: (c.min_lat + c.max_lat) * 0.5,
          zoom: 13.4,
          nonce: Date.now(),
        },
      });
      await get().refreshCities();
    } catch (err) {
      set({ error: String(err), isIngesting: false, ingestProgress: null });
    }
  },

  selectCurrentViewportBox: (halfKm = 1.0) => {
    const { mapCenter } = get();
    const dLat = halfKm / 111.32;
    const cosLat = Math.max(0.2, Math.cos((mapCenter.lat * Math.PI) / 180));
    const dLon = halfKm / (111.32 * cosLat);
    set({
      selectedBbox: {
        min_lon: mapCenter.lon - dLon,
        min_lat: mapCenter.lat - dLat,
        max_lon: mapCenter.lon + dLon,
        max_lat: mapCenter.lat + dLat,
      },
      draftBbox: null,
      selectionMode: false,
      error: null,
    });
  },

  setLeftPanelOpen: (open) => set({ leftPanelOpen: open }),
  setRightPanelOpen: (open) => set({ rightPanelOpen: open }),
  setDraftBbox: (bbox) => set({ draftBbox: bbox }),
  setMapCenter: (lon, lat) => set({ mapCenter: { lon, lat } }),
  setHoveredEntity: (entity) => set({ hoveredEntity: entity }),

  loadCachedCity: async (cityId: string) => {
    set({
      error: null,
      isIngesting: true,
      ingestProgress: { stage: "Loading", fraction: 0.5, message: "Loading .city bundle..." },
    });
    try {
      const payload = await api.loadCity(cityId);
      const [roadBuffers, transitSnapshot] = await Promise.all([
        api.getRoadsBinary(),
        api.getTransitNetwork(),
      ]);
      const c = payload.meta.bbox;
      set({
        activeCity: payload,
        roadBuffers,
        transitSnapshot,
        selectedLineId: null,
        selectedLineProfile: null,
        draftWaypoints: [],
        editorTool: "inspect",
        isochroneResult: null,
        isochroneOriginLonLat: null,
        isochroneDepS: null,
        selectLinkResult: null,
        inspectedStop: null,
        inspectedAgent: null,
        followAgent: false,
        gtfsStatusMessage: null,
        economicsSummary: null,
  economicsSummaryRunId: null,
        isOptimizing: false,
        optProgress: null,
        optPreviewLines: [],
        optResult: null,
        optStale: false,
        appliedParetoId: null,
        cityNameManual: false,
        pinnedBaselineName: null,
        userClearedBaseline: false,
        scenarioDiff: null,
        simResult: null,
        simRunProvenance: null,
        simStale: false,
        simPopulation: payload.stats.estimated_population || 60_000,
        optMaxNewLines: Math.max(
          6,
          Math.min(20, Math.round(Math.sqrt(Math.max(1, payload.meta.area_km2)) * 2.1)),
        ),
        bikeAccessEnabled: transitSnapshot.bike_access_enabled,
        parkAndRideEnabled: transitSnapshot.park_and_ride_enabled,
        demandBrushes: [],
        edgeLoads: null,
        baselineEdgeLoads: null,
        trajectories: null,
        isPlaying: false,
        colorMode: "roadClass",
        selectedBbox: c,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
        cameraJumpTarget: {
          lon: (c.min_lon + c.max_lon) * 0.5,
          lat: (c.min_lat + c.max_lat) * 0.5,
          zoom: 13.0,
          nonce: Date.now(),
        },
      });
    } catch (err) {
      set({ error: String(err), isIngesting: false, ingestProgress: null });
    }
  },

  deleteCachedCity: async (cityId: string) => {
    try {
      await api.deleteCity(cityId);
      const { activeCity } = get();
      if (activeCity?.meta.id === cityId) {
        set({
          activeCity: null,
          roadBuffers: null,
          simResult: null,
          edgeLoads: null,
          trajectories: null,
          isPlaying: false,
        });
      }
      await get().refreshCities();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  runOverpassIngest: async () => {
    const { selectedBbox, cityNameInput, fetchDem, includeBuildings } = get();
    if (!selectedBbox) {
      set({ error: "Draw a bounding box on the map first." });
      return;
    }
    set({
      error: null,
      isIngesting: true,
      ingestProgress: { stage: "Preparing", fraction: 0.02, message: "Starting Overpass ingest..." },
    });
    try {
      const payload = await api.fetchCityBbox({
        name: cityNameInput.trim() || "Untitled City",
        bbox: selectedBbox,
        fetchDem,
        includeBuildings,
      });
      const [roadBuffers, transitSnapshot] = await Promise.all([
        api.getRoadsBinary(),
        api.getTransitNetwork(),
      ]);
      const c = payload.meta.bbox;
      set({
        activeCity: payload,
        roadBuffers,
        transitSnapshot,
        selectedLineId: null,
        selectedLineProfile: null,
        draftWaypoints: [],
        editorTool: "inspect",
        isochroneResult: null,
        isochroneOriginLonLat: null,
        isochroneDepS: null,
        selectLinkResult: null,
        inspectedStop: null,
        inspectedAgent: null,
        followAgent: false,
        gtfsStatusMessage: null,
        economicsSummary: null,
  economicsSummaryRunId: null,
        isOptimizing: false,
        optProgress: null,
        optPreviewLines: [],
        optResult: null,
        optStale: false,
        appliedParetoId: null,
        cityNameManual: false,
        pinnedBaselineName: null,
        userClearedBaseline: false,
        scenarioDiff: null,
        simResult: null,
        simRunProvenance: null,
        simStale: false,
        simPopulation: payload.stats.estimated_population || 60_000,
        optMaxNewLines: Math.max(
          6,
          Math.min(20, Math.round(Math.sqrt(Math.max(1, payload.meta.area_km2)) * 2.1)),
        ),
        bikeAccessEnabled: transitSnapshot.bike_access_enabled,
        parkAndRideEnabled: transitSnapshot.park_and_ride_enabled,
        demandBrushes: [],
        edgeLoads: null,
        baselineEdgeLoads: null,
        trajectories: null,
        isPlaying: false,
        colorMode: "roadClass",
        selectedBbox: c,
        draftBbox: null,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
        cameraJumpTarget: {
          lon: (c.min_lon + c.max_lon) * 0.5,
          lat: (c.min_lat + c.max_lat) * 0.5,
          zoom: 13.0,
          nonce: Date.now(),
        },
      });
      await get().refreshCities();
    } catch (err) {
      set({ error: String(err), isIngesting: false, ingestProgress: null });
    }
  },

  runPbfIngest: async () => {
    const { selectedBbox, cityNameInput, fetchDem } = get();
    if (!selectedBbox) {
      set({ error: "Select a bounding box on the map before importing .osm.pbf." });
      return;
    }
    const pbfPath = await api.pickPbfFile();
    if (!pbfPath) return;

    set({
      error: null,
      isIngesting: true,
      ingestProgress: { stage: "ParsingPbf", fraction: 0.05, message: "Streaming .osm.pbf..." },
    });
    try {
      const payload = await api.importCityPbf({
        name: cityNameInput.trim() || "PBF City",
        pbfPath,
        bbox: selectedBbox,
        fetchDem,
      });
      const [roadBuffers, transitSnapshot] = await Promise.all([
        api.getRoadsBinary(),
        api.getTransitNetwork(),
      ]);
      const c = payload.meta.bbox;
      set({
        activeCity: payload,
        roadBuffers,
        transitSnapshot,
        selectedLineId: null,
        selectedLineProfile: null,
        draftWaypoints: [],
        editorTool: "inspect",
        isochroneResult: null,
        isochroneOriginLonLat: null,
        isochroneDepS: null,
        selectLinkResult: null,
        inspectedStop: null,
        inspectedAgent: null,
        followAgent: false,
        gtfsStatusMessage: null,
        economicsSummary: null,
  economicsSummaryRunId: null,
        isOptimizing: false,
        optProgress: null,
        optPreviewLines: [],
        optResult: null,
        optStale: false,
        appliedParetoId: null,
        cityNameManual: false,
        pinnedBaselineName: null,
        userClearedBaseline: false,
        scenarioDiff: null,
        simResult: null,
        simRunProvenance: null,
        simStale: false,
        simPopulation: payload.stats.estimated_population || 60_000,
        optMaxNewLines: Math.max(
          6,
          Math.min(20, Math.round(Math.sqrt(Math.max(1, payload.meta.area_km2)) * 2.1)),
        ),
        bikeAccessEnabled: transitSnapshot.bike_access_enabled,
        parkAndRideEnabled: transitSnapshot.park_and_ride_enabled,
        demandBrushes: [],
        edgeLoads: null,
        baselineEdgeLoads: null,
        trajectories: null,
        isPlaying: false,
        colorMode: "roadClass",
        selectedBbox: c,
        draftBbox: null,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
        cameraJumpTarget: {
          lon: (c.min_lon + c.max_lon) * 0.5,
          lat: (c.min_lat + c.max_lat) * 0.5,
          zoom: 13.0,
          nonce: Date.now(),
        },
      });
      await get().refreshCities();
    } catch (err) {
      set({ error: String(err), isIngesting: false, ingestProgress: null });
    }
  },

  cancelCurrentIngest: async () => {
    await api.cancelIngest();
  },

  run24hSimulation: async () => {
    const {
      activeCity,
      simPopulation,
      simIters,
      pointQueues,
      maxVisualTrips,
      econParams,
      cordonEnabled,
      cordonRadiusM,
      cordonTollUsd,
      demandBrushes,
      transitSnapshot,
      simInputEpoch,
    } = get();
    if (!activeCity) {
      set({ error: "Load or ingest a city before running simulation." });
      return;
    }
    const startCityId = activeCity.meta.id;
    const startEpoch = simInputEpoch;
    const snapTransitAtStart = transitSnapshot;
    const brushCountAtStart = demandBrushes.length;
    set({
      error: null,
      isSimulating: true,
      isPlaying: false,
      simProgress: {
        iteration: 0,
        total_iterations: simIters,
        fraction: 0.01,
        message: "Starting the simulation",
      },
    });
    try {
      const transitFareUsd = econParams.include_farebox_revenue
        ? econParams.fare_per_boarding_usd
        : 0;
      const result = await api.runSimulation({
        population: simPopulation,
        equilibriumIters: simIters,
        pointQueues,
        externalCommuterShare: EXTERNAL_COMMUTER_SHARE,
        seed: SEED,
        maxVisualTrips,
        transitFareUsd,
        cordonEnabled,
        cordonRadiusM,
        cordonTollUsd,
      });
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      const [edgeLoads, trajectories] = await Promise.all([
        api.getEdgeLoadsBinary(result.run_id),
        api.getTrajectoriesBinary(result.run_id),
      ]);
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      const prevColorMode = get().colorMode;
      const keepDelta =
        prevColorMode === "delta" && get().baselineEdgeLoads !== null;
      const inputsChangedInFlight =
        get().simInputEpoch !== startEpoch || get().transitSnapshot !== snapTransitAtStart;
      const brushAddedPop = demandBrushes.reduce(
        (acc, b) => acc + Math.round(Math.max(0, b.brush.added_residents)),
        0,
      );
      const effectivePopAtStart = Math.min(2_000_000, simPopulation + brushAddedPop);
      const fleet = new Map(
        result.verified_fleet.map(([id, peak_fleet, total_fleet, one_way_time_min]) =>
          [id, { peak_fleet, total_fleet, one_way_time_min }] as const
        ),
      );
      const verified = snapTransitAtStart && {
        ...snapTransitAtStart,
        validation: result.verified_validation,
        lines: snapTransitAtStart.lines.map((line) => ({ ...line, ...fleet.get(line.id) })),
      };
      set({
        simResult: result,
        economicsSummaryRunId: null,
        transitSnapshot: inputsChangedInFlight ? get().transitSnapshot : verified,
        simRunProvenance: {
          runId: result.run_id,
          population: effectivePopAtStart,
          cordonEnabled,
          cordonTollUsd,
          cordonRadiusM,
          brushCount: brushCountAtStart,
          transitSnapshot: verified,
        },
        simStale: inputsChangedInFlight,
        selectLinkResult: null,
        inspectedAgent: null,
        followAgent: false,
        edgeLoads,
        trajectories,
        isSimulating: false,
        simProgress: null,
        colorMode: keepDelta ? "delta" : "congestion",
        simTimeSec: 7.75 * 3600,
        isPlaying: true,
      });
      // Auto-pin the first clean car-only baseline ONLY when no inputs changed mid-flight!
      const shouldAutoPin =
        !inputsChangedInFlight &&
        !get().pinnedBaselineName &&
        !get().userClearedBaseline &&
        (snapTransitAtStart?.lines.length ?? 0) === 0 &&
        !cordonEnabled &&
        brushCountAtStart === 0;
      if (shouldAutoPin) {
        await get().pinCurrentAsBaselineA();
        await get().refreshEconomics();
      } else {
        await Promise.all([get().refreshEconomics(), get().refreshScenarioDiff()]);
      }
    } catch (err) {
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      set({ error: String(err), isSimulating: false, simProgress: null });
    }
  },

  cancelCurrentSimulation: async () => {
    await api.cancelSimulation();
  },

  setSimPopulation: (pop) =>
    set((s) => ({
      simPopulation: pop,
      simInputEpoch: s.simInputEpoch + 1,
      simStale: s.simResult !== null,
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),
  setSimIters: (simIters) => set((s) => ({
    simIters,
    simInputEpoch: s.simInputEpoch + 1,
    simStale: s.simResult !== null,
    optInputEpoch: s.optInputEpoch + 1,
    optStale: s.optResult !== null,
  })),
  setPointQueues: (pointQueues) => set((s) => ({
    pointQueues,
    simInputEpoch: s.simInputEpoch + 1,
    simStale: s.simResult !== null,
    optInputEpoch: s.optInputEpoch + 1,
    optStale: s.optResult !== null,
  })),
  setMaxVisualTrips: (n) => set({ maxVisualTrips: Math.max(4_000, Math.min(150_000, Math.round(n))) }),
  setSimProgress: (p) => set({ simProgress: p }),
  setSimTimeSec: (t) => set({ simTimeSec: ((t % 86400) + 86400) % 86400 }),
  setIsPlaying: (playing) => set({ isPlaying: playing }),
  setPlaybackSpeed: (speed) => set({ playbackSpeed: speed }),
  setH3Metric: (m) => set({ h3Metric: m }),
  toggleDemandView: () =>
    set((s) => {
      const isCurrentlyDemand = s.layers.h3Hexes && s.layers.desireLines && s.h3Metric === "balance";
      return {
        h3Metric: isCurrentlyDemand ? s.h3Metric : "balance",
        layers: {
          ...s.layers,
          h3Hexes: !isCurrentlyDemand,
          desireLines: !isCurrentlyDemand,
        },
      };
    }),
  setDemandBrushKind: (k) => set({ demandBrushKind: k }),
  setDemandBrushRadiusM: (r) => set({ demandBrushRadiusM: r }),
  setDemandBrushIntensity: (v) => set({ demandBrushIntensity: v }),
  placeDemandBrushAt: async (lon, lat) => {
    const { activeCity, demandBrushRadiusM, demandBrushKind, demandBrushIntensity } = get();
    if (!activeCity) return;
    try {
      const brushes = await api.addDemandBrush({
        lon,
        lat,
        radiusM: demandBrushRadiusM,
        kind: demandBrushKind,
        intensity: demandBrushIntensity,
      });
      set((s) => ({
        demandBrushes: brushes,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },
  clearAllDemandBrushes: async () => {
    try {
      await api.clearDemandBrushes();
      set((s) => ({
        demandBrushes: [],
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },

  setEditorTool: (tool) =>
    set((s) =>
      s.editorTool === tool
        ? { selectionMode: false }
        : {
            editorTool: tool,
            selectionMode: false,
            draftWaypoints: [],
          },
    ),
  addDraftWaypoint: (lon, lat) =>
    set((s) => ({ draftWaypoints: [...s.draftWaypoints, [lon, lat]] })),
  undoDraftWaypoint: () =>
    set((s) => ({ draftWaypoints: s.draftWaypoints.slice(0, -1) })),
  clearDraftWaypoints: () => set({ draftWaypoints: [] }),
  setDraftDedicatedLane: (v) => set({ draftDedicatedLane: v }),
  setDraftTspEnabled: (v) => set({ draftTspEnabled: v }),
  setDraftLocked: (v) => set({ draftLocked: v }),
  setDepotMode: (mode) => set({ depotMode: mode }),

  commitDraftLine: async () => {
    const {
      activeCity,
      editorTool,
      draftWaypoints,
      draftDedicatedLane,
      draftTspEnabled,
      draftLocked,
      transitSnapshot,
    } = get();
    if (!activeCity || draftWaypoints.length < 2) return;
    const modeMap: Partial<Record<EditorTool, TransitMode>> = {
      draw_metro: "Metro",
      draw_tram: "Tram",
      draw_brt: "Brt",
      draw_bus: "Bus",
    };
    const mode = modeMap[editorTool];
    if (!mode) return;

    const prefix = mode === "Metro" ? "M" : mode === "Tram" ? "T" : mode === "Brt" ? "BRT" : "B";
    const existingNums = (transitSnapshot?.lines ?? [])
      .filter((l) => l.mode === mode)
      .map((l) => {
        const m = l.name.match(/(\d+)$/);
        return m ? Number(m[1]) : 0;
      });
    const nextNum = Math.max(0, ...existingNums) + 1;
    const name = `${prefix}${nextNum}`;

    try {
      const snap = await api.addTransitLine({
        name,
        mode,
        waypointsLonLat: draftWaypoints,
        dedicatedLane: mode === "Brt" || (mode === "Tram" && draftDedicatedLane),
        tspEnabled: (mode === "Tram" || mode === "Brt") && draftTspEnabled,
        locked: draftLocked,
      });
      const created = snap.lines[snap.lines.length - 1];
      set((s) => ({
        transitSnapshot: snap,
        draftWaypoints: [],
        editorTool: "inspect",
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
      if (created) {
        void get().selectLineForProfile(created.id);
      }
    } catch (err) {
      set({ error: String(err) });
    }
  },

  placeDepotAt: async (lon, lat) => {
    const { activeCity, depotMode, transitSnapshot } = get();
    if (!activeCity) return;
    const num = (transitSnapshot?.depots.length ?? 0) + 1;
    const cap = depotMode === "Metro" ? 24 : depotMode === "Tram" ? 30 : 40;
    try {
      const snap = await api.addDepot({
        name: `${depotMode} Depot #${num}`,
        mode: depotMode,
        lon,
        lat,
        capacityVehicles: cap,
      });
      set((s) => ({
        transitSnapshot: snap,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  toggleLineLock: async (lineId, locked) => {
    try {
      const snap = await api.updateTransitLine({ lineId, locked });
      set((s) => ({
        transitSnapshot: snap,
        simInputEpoch: s.simInputEpoch + 1,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },

  updateLineHeadway: async (lineId, peakHeadwayS) => {
    try {
      const snap = await api.updateTransitLine({
        lineId,
        peakHeadwayS,
        offpeakHeadwayS: Math.round(peakHeadwayS * 1.5),
      });
      set((s) => ({
        transitSnapshot: snap,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  toggleLineDedicated: async (lineId, dedicated) => {
    try {
      const snap = await api.updateTransitLine({ lineId, dedicatedLane: dedicated });
      set((s) => ({
        transitSnapshot: snap,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  removeTransitLine: async (lineId) => {
    try {
      const snap = await api.deleteTransitLine(lineId);
      const sel = get().selectedLineId === lineId ? null : get().selectedLineId;
      set((s) => ({
        transitSnapshot: snap,
        selectedLineId: sel,
        selectedLineProfile: sel === null ? null : s.selectedLineProfile,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  removeDepot: async (depotId) => {
    try {
      const snap = await api.deleteDepot(depotId);
      set((s) => ({
        transitSnapshot: snap,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  clearTransitNetwork: async () => {
    try {
      const snap = await api.clearTransit();
      transitAccessSeqCounter++;
      set((s) => ({
        transitSnapshot: snap,
        bikeAccessEnabled: snap.bike_access_enabled,
        parkAndRideEnabled: snap.park_and_ride_enabled,
        selectedLineId: null,
        selectedLineProfile: null,
        appliedParetoId: null,
        gtfsStatusMessage: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  importGtfs: async () => {
    const { activeCity, isOptimizing } = get();
    if (!activeCity || isOptimizing) {
      if (!activeCity) set({ error: "Load or ingest a city before importing GTFS." });
      return;
    }
    const path = await api.pickGtfsFile();
    if (!path || get().activeCity !== activeCity || get().isOptimizing || get().isImportingOsm) return;
    try {
      const res = await api.importGtfsZip(path);
      if (get().activeCity !== activeCity) return;
      transitAccessSeqCounter++;
      set((s) => ({
        transitSnapshot: res.snapshot,
        bikeAccessEnabled: res.snapshot.bike_access_enabled,
        parkAndRideEnabled: res.snapshot.park_and_ride_enabled,
        selectedLineId: null,
        selectedLineProfile: null,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        gtfsStatusMessage: `Imported ${res.imported_lines} lines (${res.imported_stops} stops, ${res.skipped_routes} skipped)`,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  importOsmTransit: async () => {
    const { activeCity, isImportingOsm, isOptimizing } = get();
    if (!activeCity || isImportingOsm || isOptimizing) {
      if (!activeCity) set({ error: "Load or ingest a city before importing OSM transit." });
      return;
    }
    set({ isImportingOsm: true, error: null, gtfsStatusMessage: "Fetching existing OSM tram/rail routes..." });
    try {
      const res = await api.importOsmTransit();
      if (get().activeCity !== activeCity) {
        set({ isImportingOsm: false });
        return;
      }
      transitAccessSeqCounter++;
      set((s) => ({
        transitSnapshot: res.snapshot,
        bikeAccessEnabled: res.snapshot.bike_access_enabled,
        parkAndRideEnabled: res.snapshot.park_and_ride_enabled,
        selectedLineId: null,
        selectedLineProfile: null,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        isImportingOsm: false,
        gtfsStatusMessage: `Imported ${res.imported_lines} existing OSM lines (${res.imported_stops} stops, locked)`,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ isImportingOsm: false, gtfsStatusMessage: null, error: String(err) });
    }
  },

  setTransitAccess: async (patch) => {
    const cur = get();
    if (!cur.activeCity) return;
    const nextBike = patch.bike ?? cur.bikeAccessEnabled;
    const nextPnr = patch.pnr ?? cur.parkAndRideEnabled;
    const seq = ++transitAccessSeqCounter;
    // Optimistically update local flags immediately so rapid double-toggles read fresh state!
    set({ bikeAccessEnabled: nextBike, parkAndRideEnabled: nextPnr });
    try {
      // Serialize backend writes too. Ignoring stale responses alone could leave
      // the backend with the older flags if the requests finished out of order.
      const write = accessWrites.then(() => {
        if (seq !== transitAccessSeqCounter || get().activeCity !== cur.activeCity) return null;
        return api.setTransitAccessOptions(nextBike, nextPnr);
      });
      accessWrites = write.then(() => undefined, () => undefined);
      const snapshot = await write;
      if (!snapshot || seq !== transitAccessSeqCounter || get().activeCity !== cur.activeCity) return;
      set((s) => ({
        bikeAccessEnabled: snapshot.bike_access_enabled,
        parkAndRideEnabled: snapshot.park_and_ride_enabled,
        transitSnapshot: snapshot,
        appliedParetoId: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
        error: null,
      }));
    } catch (err) {
      if (seq === transitAccessSeqCounter && get().activeCity === cur.activeCity) {
        const snap = await api.getTransitNetwork().catch(() => get().transitSnapshot);
        if (seq !== transitAccessSeqCounter || get().activeCity !== cur.activeCity) return;
        set({
          transitSnapshot: snap,
          bikeAccessEnabled: snap?.bike_access_enabled ?? cur.bikeAccessEnabled,
          parkAndRideEnabled: snap?.park_and_ride_enabled ?? cur.parkAndRideEnabled,
          error: String(err),
        });
      }
    }
  },

  selectLineForProfile: async (lineId) => {
    if (lineId === null) {
      set({ selectedLineId: null, selectedLineProfile: null });
      return;
    }
    try {
      const prof = await api.getLineVerticalProfile(lineId);
      set({
        selectedLineId: lineId,
        selectedLineProfile: prof,
        selectLinkResult: null,
        inspectedStop: null,
        inspectedAgent: null,
        followAgent: false,
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  setIsochroneMode: async (mode) => {
    set({ isochroneMode: mode });
    const { isochroneOriginLonLat, isochroneDepS } = get();
    if (isochroneOriginLonLat) {
      // Preserve exact departure time for strict apples-to-apples Car vs Transit comparison
      await get().computeIsochroneAt(
        isochroneOriginLonLat[0],
        isochroneOriginLonLat[1],
        isochroneDepS ?? undefined,
      );
    }
  },

  setIsochroneDepS: async (depS) => {
    const origin = get().isochroneOriginLonLat;
    if (origin) {
      await get().computeIsochroneAt(origin[0], origin[1], depS);
    }
  },

  computeIsochroneAt: async (lon, lat, depSOverride) => {
    const { activeCity, isochroneMode, simTimeSec } = get();
    if (!activeCity) return;
    const seq = ++isoSeqCounter;
    const startCityId = activeCity.meta.id;
    const depS = Math.floor(depSOverride ?? simTimeSec);
    // Record requested origin & departure synchronously so rapid Mode/Time clicks never read stale values!
    set({ isochroneOriginLonLat: [lon, lat], isochroneDepS: depS });
    try {
      const res = await api.computeIsochrone({
        lon,
        lat,
        depS,
        mode: isochroneMode,
      });
      if (seq !== isoSeqCounter || get().activeCity?.meta.id !== startCityId) {
        return;
      }
      set({
        isochroneResult: res,
        isochroneOriginLonLat: [lon, lat],
        isochroneDepS: depS,
        error: null,
      });
    } catch (err) {
      if (seq === isoSeqCounter && get().activeCity?.meta.id === startCityId) {
        set({ error: String(err) });
      }
    }
  },

  clearIsochrone: () => {
    isoSeqCounter++;
    set({ isochroneResult: null, isochroneOriginLonLat: null, isochroneDepS: null });
  },

  setOptimizerOpen: (open) =>
    set((s) => ({
      optimizerOpen: open,
      rightPanelOpen: open ? true : s.rightPanelOpen,
    })),
  updateEconParams: (patch) => {
    set((s) => {
      const econParams = { ...s.econParams, ...patch };
      const fareChanged = econParams.fare_per_boarding_usd !== s.econParams.fare_per_boarding_usd ||
        econParams.include_farebox_revenue !== s.econParams.include_farebox_revenue;
      return {
        econParams,
        simInputEpoch: s.simInputEpoch + Number(fareChanged),
        simStale: s.simStale || (fareChanged && s.simResult !== null),
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
      };
    });
    void get().refreshEconomics();
    void get().refreshScenarioDiff();
  },
  toggleOptMode: (mode) =>
    set((s) => {
      const has = s.optAllowedModes.includes(mode);
      if (has && s.optAllowedModes.length === 1) return s;
      return {
        optAllowedModes: has
          ? s.optAllowedModes.filter((m) => m !== mode)
          : [...s.optAllowedModes, mode],
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
      };
    }),
  setOptMaxNewLines: (n) =>
    set((s) => ({
      optMaxNewLines: n,
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),
  setOptIterations: (n) =>
    set((s) => ({
      optIterations: n,
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),
  setOptVerify: (optVerify) => set({ optVerify }),
  setOptWeight: (key, val) =>
    set((s) => ({
      optWeights: { ...s.optWeights, [key]: val },
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),
  setOptProgress: (p) =>
    set((s) => {
      if (!p) return { optProgress: null, optPreviewLines: [] };
      if (!s.isOptimizing) return s;
      return {
        optProgress: p,
        optPreviewLines:
          p.preview_lines !== undefined && p.preview_lines !== null
            ? p.preview_lines
            : s.optPreviewLines,
      };
    }),
  setCordonEnabled: (v) =>
    set((s) => ({
      cordonEnabled: v,
      simInputEpoch: s.simInputEpoch + 1,
      simStale: s.simResult !== null,
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),
  setCordonRadiusM: (r) =>
    set((s) => ({
      cordonRadiusM: r,
      simInputEpoch: s.cordonEnabled ? s.simInputEpoch + 1 : s.simInputEpoch,
      simStale: s.simStale || (s.simResult !== null && s.cordonEnabled),
      optInputEpoch: s.cordonEnabled ? s.optInputEpoch + 1 : s.optInputEpoch,
      optStale: s.optStale || (s.optResult !== null && s.cordonEnabled),
    })),
  setCordonTollUsd: (toll) =>
    set((s) => ({
      cordonTollUsd: toll,
      simInputEpoch: s.cordonEnabled ? s.simInputEpoch + 1 : s.simInputEpoch,
      simStale: s.simStale || (s.simResult !== null && s.cordonEnabled),
      optInputEpoch: s.cordonEnabled ? s.optInputEpoch + 1 : s.optInputEpoch,
      optStale: s.optStale || (s.optResult !== null && s.cordonEnabled),
    })),

  refreshEconomics: async () => {
    if (!get().activeCity) return;
    try {
      const { activeCity, econParams, simInputEpoch, simResult } = get();
      const sum = await api.evaluateTransitEconomics(econParams);
      const current = get();
      if (current.activeCity === activeCity && current.econParams === econParams &&
          current.simInputEpoch === simInputEpoch && current.simResult === simResult) {
        set({
          economicsSummary: sum,
          economicsSummaryRunId: !current.simStale && simResult ? simResult.run_id : null,
        });
      }
    } catch {
      // Ignore transient errors before city load
    }
  },

  runLockAndOptimize: async () => {
    if (get().isImportingOsm || get().isOptimizing) return;
    const {
      activeCity,
      simPopulation,
      econParams,
      optWeights,
      optAllowedModes,
      optMaxNewLines,
      optIterations,
      optVerify,
    } = get();
    if (!activeCity) {
      set({ error: "Load or ingest a city before running the optimizer." });
      return;
    }
    const startCityId = activeCity.meta.id;
    const startOptEpoch = get().optInputEpoch;
    const { loadedPolicy, useRlPolicy, cordonEnabled, cordonRadiusM, cordonTollUsd } = get();
    set({
      error: null,
      isOptimizing: true,
      optStale: false,
      optPreviewLines: [],
      optProgress: {
        iteration: 0,
        total_iterations: optIterations,
        evaluated_candidates: 0,
        pareto_size: 0,
        best_score: 0,
        fraction: 0.02,
        message: "Starting the search",
      },
    });
    try {
      const res = await api.runOptimizer({
        population: simPopulation,
        externalCommuterShare: EXTERNAL_COMMUTER_SHARE,
        econ: econParams,
        weights: optWeights,
        allowedModes: optAllowedModes,
        maxNewLines: optMaxNewLines,
        maxIterations: optIterations,
        pointQueues: get().pointQueues,
        equilibriumIters: get().simIters,
        paretoCount: 4,
        seed: SEED,
        useRlPolicy: Boolean(useRlPolicy && loadedPolicy !== null),
        verify: optVerify,
        cordonEnabled,
        cordonRadiusM,
        cordonTollUsd,
      });
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      const changedInFlight = get().optInputEpoch !== startOptEpoch;
      set({
        optResult: res,
        optStale: changedInFlight,
        appliedParetoId: null,
        isOptimizing: false,
        optProgress: null,
        optPreviewLines: [],
      });
    } catch (err) {
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      set({ error: String(err), isOptimizing: false, optProgress: null, optPreviewLines: [] });
    }
  },

  cancelCurrentOptimizer: async () => {
    await api.cancelOptimizer();
  },

  applyParetoAlt: async (solutionId) => {
    if (get().optStale) return;
    try {
      const res = await api.applyParetoSolution(solutionId);
      transitAccessSeqCounter++;
      set((s) => ({
        transitSnapshot: res.snapshot,
        bikeAccessEnabled: res.snapshot.bike_access_enabled,
        parkAndRideEnabled: res.snapshot.park_and_ride_enabled,
        economicsSummary: res.economics,
        economicsSummaryRunId: null,
        appliedParetoId: solutionId,
        selectedLineId: null,
        selectedLineProfile: null,
        inspectedStop: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },

  restorePreOptimizerNetwork: async () => {
    try {
      const snapshot = await api.restorePreOptimizerNetwork();
      transitAccessSeqCounter++;
      set((s) => ({
        transitSnapshot: snapshot,
        bikeAccessEnabled: snapshot.bike_access_enabled,
        parkAndRideEnabled: snapshot.park_and_ride_enabled,
        appliedParetoId: null,
        selectedLineId: null,
        selectedLineProfile: null,
        inspectedStop: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      void get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  pinCurrentAsBaselineA: async () => {
    const { activeCity, simResult, simRunProvenance, edgeLoads, econParams } = get();
    if (!activeCity || !simResult) {
      set({ error: "Run a 24h simulation first to pin Scenario A baseline." });
      return;
    }
    const seq = ++baselineSeqCounter;
    const startCityId = activeCity.meta.id;
    const startRunId = simResult.run_id;
    const capturedEdgeLoads = edgeLoads;
    const lineCnt = simRunProvenance?.transitSnapshot?.lines.length ?? 0;
    const label = lineCnt === 0 ? "Car Baseline A" : `Scenario A (${lineCnt} lines)`;
    try {
      const pinned = await api.pinScenarioBaseline(label, econParams);
      if (
        seq !== baselineSeqCounter ||
        get().activeCity?.meta.id !== startCityId ||
        get().simResult?.run_id !== startRunId
      ) {
        return;
      }
      set({
        pinnedBaselineName: pinned,
        userClearedBaseline: false,
        baselineEdgeLoads: capturedEdgeLoads,
        scenarioDiff: null,
        error: null,
      });
      await get().refreshScenarioDiff();
    } catch (err) {
      if (seq === baselineSeqCounter) {
        set({ error: String(err) });
      }
    }
  },

  clearBaselineA: async () => {
    baselineSeqCounter++;
    set((s) => ({
      pinnedBaselineName: null,
      userClearedBaseline: true,
      baselineEdgeLoads: null,
      scenarioDiff: null,
      colorMode: s.colorMode === "delta" ? "congestion" : s.colorMode,
    }));
    await api.clearScenarioBaseline();
  },

  refreshScenarioDiff: async () => {
    const { pinnedBaselineName, simResult, activeCity, econParams } = get();
    if (!pinnedBaselineName || !simResult || !activeCity || get().simStale) return;
    const seq = baselineSeqCounter;
    const startCityId = activeCity.meta.id;
    const startRunId = simResult.run_id;
    try {
      const diff = await api.getScenarioDiff(econParams);
      if (
        seq !== baselineSeqCounter ||
        !get().pinnedBaselineName ||
        get().activeCity?.meta.id !== startCityId ||
        get().simResult?.run_id !== startRunId || get().econParams !== econParams || get().simStale
      ) {
        return;
      }
      set({ scenarioDiff: diff });
    } catch {
      // Ignore if baseline not ready
    }
  },

  loadPolicyFromDisk: async () => {
    try {
      const path = await api.pickPolicyFile();
      if (!path) return;
      const sum = await api.loadRlPolicy(path);
      set((s) => ({
        loadedPolicy: sum,
        useRlPolicy: true,
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },

  unloadPolicy: async () => {
    try {
      await api.clearRlPolicy();
      set((s) => ({
        loadedPolicy: null,
        useRlPolicy: false,
        optInputEpoch: s.optInputEpoch + 1,
        optStale: s.optResult !== null,
        error: null,
      }));
    } catch (err) {
      set({ error: String(err) });
    }
  },

  hydrateRlPolicyStatus: async () => {
    try {
      const sum = await api.getRlPolicyStatus();
      set((s) => ({
        loadedPolicy: sum,
        useRlPolicy: sum ? s.useRlPolicy : false,
      }));
    } catch {
      // Ignore hydration errors in pure browser preview mode
    }
  },

  setUseRlPolicy: (use) =>
    set((s) => ({
      useRlPolicy: use,
      optInputEpoch: s.optInputEpoch + 1,
      optStale: s.optResult !== null,
    })),

  runSelectLinkAt: async (lon, lat) => {
    const { activeCity, simResult } = get();
    if (!activeCity || !simResult) return;
    const seq = ++xraySeqCounter;
    const startCityId = activeCity.meta.id;
    const startRunId = simResult.run_id;
    try {
      const res = await api.selectLinkAnalysis(lon, lat);
      const cur = get();
      if (
        seq !== xraySeqCounter ||
        cur.activeCity?.meta.id !== startCityId ||
        cur.simResult?.run_id !== startRunId
      ) {
        return;
      }
      set({
        selectLinkResult: res,
        inspectedStop: null,
        inspectedAgent: null,
        selectedLineId: null,
        selectedLineProfile: null,
        followAgent: false,
        error: null,
      });
    } catch (err) {
      if (seq === xraySeqCounter) {
        set({ error: String(err) });
      }
    }
  },
  clearSelectLink: () => {
    xraySeqCounter++;
    set({ selectLinkResult: null });
  },
  buildLineFromSelectLink: async (mode) => {
    const { selectLinkResult, transitSnapshot } = get();
    if (!selectLinkResult || selectLinkResult.suggested_corridor_lonlat.length < 2) return;
    const prefix = mode === "Metro" ? "M" : mode === "Tram" ? "T" : mode === "Brt" ? "BRT" : "B";
    const count = (transitSnapshot?.lines.filter((l) => l.mode === mode).length ?? 0) + 1;
    try {
      const snap = await api.addTransitLine({
        name: `${prefix}${count} (Relief)`,
        mode,
        waypointsLonLat: selectLinkResult.suggested_corridor_lonlat,
        dedicatedLane: mode === "Brt" || mode === "Tram",
        tspEnabled: mode === "Brt" || mode === "Tram",
        locked: false,
      });
      set((s) => ({
        transitSnapshot: snap,
        appliedParetoId: null,
        economicsSummaryRunId: null,
        selectLinkResult: null,
        inspectedStop: null,
        simInputEpoch: s.simInputEpoch + 1,
        simStale: s.simResult !== null,
        error: null,
      }));
      await get().refreshEconomics();
    } catch (err) {
      set({ error: String(err) });
    }
  },
  inspectTransitStop: (stop) => {
    xraySeqCounter++;
    set({
      inspectedStop: stop,
      selectLinkResult: null,
      inspectedAgent: null,
      selectedLineId: stop ? null : get().selectedLineId,
      selectedLineProfile: stop ? null : get().selectedLineProfile,
      followAgent: false,
    });
  },
  inspectAgentByTripId: async (tripId) => {
    if (tripId === 0xffffffff) return;
    const { activeCity, simResult } = get();
    if (!activeCity || !simResult) return;
    const seq = ++xraySeqCounter;
    const startCityId = activeCity.meta.id;
    const startRunId = simResult.run_id;
    try {
      const tour = await api.inspectAgent(tripId);
      const cur = get();
      if (
        seq !== xraySeqCounter ||
        cur.activeCity?.meta.id !== startCityId ||
        cur.simResult?.run_id !== startRunId
      ) {
        return;
      }
      if (tour) {
        set({
          inspectedAgent: tour,
          inspectedStop: null,
          selectLinkResult: null,
          selectedLineId: null,
          selectedLineProfile: null,
          followAgent: false,
          error: null,
        });
      }
    } catch (err) {
      if (seq === xraySeqCounter) {
        set({ error: String(err) });
      }
    }
  },
  selectAgentLeg: (tripId, departureS) => {
    xraySeqCounter++;
    const traj = get().trajectories;
    const hasSampledTrack = traj !== null && findTrajectorySlot(traj, tripId) >= 0;
    set((s) => ({
      simTimeSec: ((departureS % 86400) + 86400) % 86400,
      followAgent: hasSampledTrack ? s.followAgent : false,
      inspectedAgent: s.inspectedAgent
        ? { ...s.inspectedAgent, selected_trip_id: tripId }
        : null,
    }));
  },
  clearInspectedAgent: () => {
    xraySeqCounter++;
    set({ inspectedAgent: null, followAgent: false });
  },
  setFollowAgent: (v) => set({ followAgent: v }),
  exportCaseStudyReport: async () => {
    const {
      activeCity,
      simResult,
      simRunProvenance,
      transitSnapshot,
      economicsSummary,
      scenarioDiff,
      simPopulation,
      cordonEnabled,
      cordonTollUsd,
      cordonRadiusM,
      demandBrushes,
    } = get();
    if (!activeCity || !simResult) return;
    const prov = simRunProvenance;
    const html = buildTaktCaseStudyHtml({
      city: activeCity,
      sim: simResult,
      transit: prov ? prov.transitSnapshot : transitSnapshot,
      economics: economicsSummary,
      diff: scenarioDiff,
      population: prov ? prov.population : simPopulation,
      cordonEnabled: prov ? prov.cordonEnabled : cordonEnabled,
      cordonTollUsd: prov ? prov.cordonTollUsd : cordonTollUsd,
      cordonRadiusM: prov ? prov.cordonRadiusM : cordonRadiusM,
      brushCount: prov ? prov.brushCount : demandBrushes.length,
    });
    const slug = activeCity.meta.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    const filename = `takt-report-${slug || "city"}.html`;
    try {
      if (api.isTauriRuntime()) {
        await api.saveHtmlReportDialog(filename, html);
      } else {
        triggerHtmlDownload(filename, html);
      }
    } catch (err) {
      set({ error: String(err) });
    }
  },

  setSelectionMode: (active) =>
    set({ selectionMode: active, editorTool: active ? "inspect" : get().editorTool }),
  setSelectedBbox: (bbox) => set({ selectedBbox: bbox }),
  setCityNameInput: (name) => set({ cityNameInput: name, cityNameManual: name.trim().length > 0 }),
  setFetchDem: (v) => set({ fetchDem: v }),
  setIncludeBuildings: (v) => set({ includeBuildings: v }),
  setIngestProgress: (p) => set({ ingestProgress: p }),
  setColorMode: (mode) => set({ colorMode: mode }),
  toggleLayer: (key) =>
    set((s) => ({
      layers: { ...s.layers, [key]: !s.layers[key] },
    })),
  setHoverInfo: (info) => set({ hoverInfo: info }),
  clearError: () => set({ error: null }),
  jumpTo: (lon, lat, zoom = 13.0) =>
    set({ cameraJumpTarget: { lon, lat, zoom, nonce: Date.now() } }),
  flyToPlace: (lon, lat, zoom, label) =>
    set((s) => ({
      followAgent: false,
      cameraJumpTarget: { lon, lat, zoom, nonce: Date.now(), smooth: true },
      // Auto-populate the pending import name unless the user manually edited it
      cityNameInput: !s.cityNameManual && label ? label : s.cityNameInput,
    })),
}));
