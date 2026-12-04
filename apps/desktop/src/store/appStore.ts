import { create } from "zustand";
import type {
  DecodedEdgeLoads,
  DecodedRoadBuffers,
  DecodedTrajectories,
} from "../ipc/binary";
import * as api from "../ipc/client";
import type {
  BBox,
  CachedCitySummary,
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
  RoadColorMode,
  ScenarioDiff,
  SimProgress,
  SimulationPayload,
  TransitMode,
  TransitNetworkSnapshotDto,
} from "../ipc/types";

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

interface AppStoreState {
  cachedCities: CachedCitySummary[];
  activeCity: LoadedCityPayload | null;
  roadBuffers: DecodedRoadBuffers | null;

  // Stage 2: Demand & 24h Simulation state
  simResult: SimulationPayload | null;
  edgeLoads: DecodedEdgeLoads | null;
  trajectories: DecodedTrajectories | null;
  isSimulating: boolean;
  simProgress: SimProgress | null;
  simPopulation: number;
  simIters: number;
  simTimeSec: number;
  isPlaying: boolean;
  playbackSpeed: number;
  h3Metric: H3MetricMode;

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
  gtfsStatusMessage: string | null;

  // Stage 4: Economics (CAPEX/OPEX/NPV), Lock & Optimize Pareto Front, A/B Scenario Diff
  econParams: EconParamsRequest;
  economicsSummary: EconomicsSummary | null;
  optimizerOpen: boolean;
  optAllowedModes: TransitMode[];
  optMaxNewLines: number;
  optIterations: number;
  optWeights: ObjectiveWeights;
  isOptimizing: boolean;
  optProgress: OptimizerProgress | null;
  optResult: OptimizationPayloadDto | null;
  appliedParetoId: number | null;
  pinnedBaselineName: string | null;
  scenarioDiff: ScenarioDiff | null;

  // Stage 5: RL Neural Policy Plug-in (.onnx / .json)
  loadedPolicy: PolicySummary | null;
  useRlPolicy: boolean;

  selectionMode: boolean;
  selectedBbox: BBox | null;
  cityNameInput: string;
  fetchDem: boolean;
  includeBuildings: boolean;

  isIngesting: boolean;
  ingestProgress: IngestProgress | null;
  error: string | null;

  colorMode: RoadColorMode;
  layers: LayerVisibility;
  hoverInfo: HoverInfo | null;
  cameraJumpTarget: { lon: number; lat: number; zoom: number; nonce: number } | null;

  refreshCities: () => Promise<void>;
  loadCachedCity: (cityId: string) => Promise<void>;
  deleteCachedCity: (cityId: string) => Promise<void>;
  runOverpassIngest: () => Promise<void>;
  runPbfIngest: () => Promise<void>;
  cancelCurrentIngest: () => Promise<void>;

  run24hSimulation: () => Promise<void>;
  cancelCurrentSimulation: () => Promise<void>;
  setSimPopulation: (pop: number) => void;
  setSimIters: (iters: number) => void;
  setSimProgress: (p: SimProgress | null) => void;
  setSimTimeSec: (t: number) => void;
  setIsPlaying: (playing: boolean) => void;
  setPlaybackSpeed: (speed: number) => void;
  setH3Metric: (m: H3MetricMode) => void;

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
  importGtfs: () => Promise<void>;
  selectLineForProfile: (lineId: number | null) => Promise<void>;
  setIsochroneMode: (mode: IsochroneMode) => Promise<void>;
  computeIsochroneAt: (lon: number, lat: number) => Promise<void>;
  clearIsochrone: () => void;

  setOptimizerOpen: (open: boolean) => void;
  updateEconParams: (patch: Partial<EconParamsRequest>) => void;
  toggleOptMode: (mode: TransitMode) => void;
  setOptMaxNewLines: (n: number) => void;
  setOptIterations: (n: number) => void;
  setOptWeight: (key: keyof ObjectiveWeights, val: number) => void;
  setOptProgress: (p: OptimizerProgress | null) => void;
  refreshEconomics: () => Promise<void>;
  runLockAndOptimize: () => Promise<void>;
  cancelCurrentOptimizer: () => Promise<void>;
  applyParetoAlt: (solutionId: number) => Promise<void>;
  pinCurrentAsBaselineA: () => Promise<void>;
  clearBaselineA: () => Promise<void>;
  refreshScenarioDiff: () => Promise<void>;

  loadPolicyFromDisk: () => Promise<void>;
  unloadPolicy: () => Promise<void>;
  hydrateRlPolicyStatus: () => Promise<void>;
  setUseRlPolicy: (use: boolean) => void;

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
}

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
  edgeLoads: null,
  trajectories: null,
  isSimulating: false,
  simProgress: null,
  simPopulation: 60_000,
  simIters: 5,
  simTimeSec: 8 * 3600, // Start timeline at 08:00 AM Peak
  isPlaying: false,
  playbackSpeed: 180,
  h3Metric: "residents",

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
  optimizerOpen: false,
  optAllowedModes: ["Bus", "Brt", "Tram", "Metro"],
  optMaxNewLines: 5,
  optIterations: 36,
  optWeights: {
    travel_time: 0.3,
    transit_share: 0.25,
    npv_cost: 0.2,
    equity_p90: 0.15,
    co2_reduction: 0.1,
  },
  isOptimizing: false,
  optProgress: null,
  optResult: null,
  appliedParetoId: null,
  pinnedBaselineName: null,
  scenarioDiff: null,

  loadedPolicy: null,
  useRlPolicy: true,

  selectionMode: false,
  selectedBbox: null,
  cityNameInput: "Selected Zone",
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
    desireLines: true,
    transit: true,
    isochrone: true,
  },
  hoverInfo: null,
  cameraJumpTarget: null,

  refreshCities: async () => {
    try {
      const cities = await api.listCities();
      set({ cachedCities: cities });
    } catch (err) {
      set({ error: String(err) });
    }
  },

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
        gtfsStatusMessage: null,
        economicsSummary: null,
        isOptimizing: false,
        optProgress: null,
        optResult: null,
        appliedParetoId: null,
        pinnedBaselineName: null,
        scenarioDiff: null,
        simResult: null,
        edgeLoads: null,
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
      const roadBuffers = await api.getRoadsBinary();
      set({
        activeCity: payload,
        roadBuffers,
        simResult: null,
        edgeLoads: null,
        trajectories: null,
        isPlaying: false,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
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
      const roadBuffers = await api.getRoadsBinary();
      set({
        activeCity: payload,
        roadBuffers,
        simResult: null,
        edgeLoads: null,
        trajectories: null,
        isPlaying: false,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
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
    const { activeCity, simPopulation, simIters } = get();
    if (!activeCity) {
      set({ error: "Load or ingest a city before running simulation." });
      return;
    }
    set({
      error: null,
      isSimulating: true,
      isPlaying: false,
      simProgress: {
        iteration: 0,
        total_iterations: simIters,
        fraction: 0.01,
        message: "Starting 24-hour demand + equilibrium simulation...",
      },
    });
    try {
      const result = await api.runSimulation({
        population: simPopulation,
        equilibriumIters: simIters,
        externalCommuterShare: 0.14,
        seed: 42,
        maxVisualTrips: 24_000,
      });
      const [edgeLoads, trajectories] = await Promise.all([
        api.getEdgeLoadsBinary(),
        api.getTrajectoriesBinary(),
      ]);
      set({
        simResult: result,
        edgeLoads,
        trajectories,
        isSimulating: false,
        simProgress: null,
        colorMode: "congestion",
        simTimeSec: 7.75 * 3600,
        isPlaying: true,
      });
      await Promise.all([get().refreshEconomics(), get().refreshScenarioDiff()]);
    } catch (err) {
      set({ error: String(err), isSimulating: false, simProgress: null });
    }
  },

  cancelCurrentSimulation: async () => {
    await api.cancelSimulation();
  },

  setSimPopulation: (pop) => set({ simPopulation: pop }),
  setSimIters: (iters) => set({ simIters: iters }),
  setSimProgress: (p) => set({ simProgress: p }),
  setSimTimeSec: (t) => set({ simTimeSec: ((t % 86400) + 86400) % 86400 }),
  setIsPlaying: (playing) => set({ isPlaying: playing }),
  setPlaybackSpeed: (speed) => set({ playbackSpeed: speed }),
  setH3Metric: (m) => set({ h3Metric: m }),

  setEditorTool: (tool) =>
    set({
      editorTool: tool,
      selectionMode: false,
      draftWaypoints: [],
    }),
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
    const countOfMode =
      (transitSnapshot?.lines.filter((l) => l.mode === mode).length ?? 0) + 1;
    const name = `${prefix}${countOfMode}`;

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
      set({
        transitSnapshot: snap,
        draftWaypoints: [],
        error: null,
      });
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
      set({ transitSnapshot: snap, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  toggleLineLock: async (lineId, locked) => {
    try {
      const snap = await api.updateTransitLine({ lineId, locked });
      set({ transitSnapshot: snap, error: null });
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
      set({ transitSnapshot: snap, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  toggleLineDedicated: async (lineId, dedicated) => {
    try {
      const snap = await api.updateTransitLine({ lineId, dedicatedLane: dedicated });
      set({ transitSnapshot: snap, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  removeTransitLine: async (lineId) => {
    try {
      const snap = await api.deleteTransitLine(lineId);
      const sel = get().selectedLineId === lineId ? null : get().selectedLineId;
      set({
        transitSnapshot: snap,
        selectedLineId: sel,
        selectedLineProfile: sel === null ? null : get().selectedLineProfile,
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  removeDepot: async (depotId) => {
    try {
      const snap = await api.deleteDepot(depotId);
      set({ transitSnapshot: snap, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  clearTransitNetwork: async () => {
    try {
      const snap = await api.clearTransit();
      set({
        transitSnapshot: snap,
        selectedLineId: null,
        selectedLineProfile: null,
        gtfsStatusMessage: null,
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  importGtfs: async () => {
    const { activeCity } = get();
    if (!activeCity) {
      set({ error: "Load or ingest a city before importing GTFS." });
      return;
    }
    const path = await api.pickGtfsFile();
    if (!path) return;
    try {
      const res = await api.importGtfsZip(path);
      set({
        transitSnapshot: res.snapshot,
        selectedLineId: null,
        selectedLineProfile: null,
        gtfsStatusMessage: `Imported ${res.imported_lines} lines (${res.imported_stops} stops, ${res.skipped_routes} skipped)`,
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  selectLineForProfile: async (lineId) => {
    if (lineId === null) {
      set({ selectedLineId: null, selectedLineProfile: null });
      return;
    }
    try {
      const prof = await api.getLineVerticalProfile(lineId);
      set({ selectedLineId: lineId, selectedLineProfile: prof, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  setIsochroneMode: async (mode) => {
    set({ isochroneMode: mode });
    const origin = get().isochroneOriginLonLat;
    if (origin) {
      await get().computeIsochroneAt(origin[0], origin[1]);
    }
  },

  computeIsochroneAt: async (lon, lat) => {
    const { activeCity, isochroneMode, simTimeSec } = get();
    if (!activeCity) return;
    try {
      const res = await api.computeIsochrone({
        lon,
        lat,
        depS: Math.floor(simTimeSec),
        mode: isochroneMode,
      });
      set({
        isochroneResult: res,
        isochroneOriginLonLat: [lon, lat],
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  clearIsochrone: () => set({ isochroneResult: null, isochroneOriginLonLat: null }),

  setOptimizerOpen: (open) => set({ optimizerOpen: open }),
  updateEconParams: (patch) => {
    set((s) => ({ econParams: { ...s.econParams, ...patch } }));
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
      };
    }),
  setOptMaxNewLines: (n) => set({ optMaxNewLines: n }),
  setOptIterations: (n) => set({ optIterations: n }),
  setOptWeight: (key, val) =>
    set((s) => ({ optWeights: { ...s.optWeights, [key]: val } })),
  setOptProgress: (p) => set({ optProgress: p }),

  refreshEconomics: async () => {
    if (!get().activeCity) return;
    try {
      const sum = await api.evaluateTransitEconomics(get().econParams);
      set({ economicsSummary: sum });
    } catch {
      // Ignore transient errors before city load
    }
  },

  runLockAndOptimize: async () => {
    const {
      activeCity,
      simPopulation,
      econParams,
      optWeights,
      optAllowedModes,
      optMaxNewLines,
      optIterations,
    } = get();
    if (!activeCity) {
      set({ error: "Load or ingest a city before running the optimizer." });
      return;
    }
    const startCityId = activeCity.meta.id;
    const { loadedPolicy, useRlPolicy } = get();
    set({
      error: null,
      isOptimizing: true,
      optProgress: {
        iteration: 0,
        total_iterations: optIterations,
        evaluated_candidates: 0,
        pareto_size: 0,
        best_score: 0,
        fraction: 0.02,
        message: "Starting Lock & Optimize ALNS search...",
      },
    });
    try {
      const res = await api.runOptimizer({
        population: simPopulation,
        econ: econParams,
        weights: optWeights,
        allowedModes: optAllowedModes,
        maxNewLines: optMaxNewLines,
        maxIterations: optIterations,
        paretoCount: 4,
        seed: 2026,
        useRlPolicy: Boolean(useRlPolicy && loadedPolicy !== null),
      });
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      set({
        optResult: res,
        appliedParetoId: null,
        isOptimizing: false,
        optProgress: null,
      });
    } catch (err) {
      if (get().activeCity?.meta.id !== startCityId) {
        return;
      }
      set({ error: String(err), isOptimizing: false, optProgress: null });
    }
  },

  cancelCurrentOptimizer: async () => {
    await api.cancelOptimizer();
  },

  applyParetoAlt: async (solutionId) => {
    try {
      const res = await api.applyParetoSolution(solutionId);
      set({
        transitSnapshot: res.snapshot,
        economicsSummary: res.economics,
        appliedParetoId: solutionId,
        selectedLineId: null,
        selectedLineProfile: null,
        error: null,
      });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  pinCurrentAsBaselineA: async () => {
    const { activeCity, simResult, transitSnapshot, econParams } = get();
    if (!activeCity || !simResult) {
      set({ error: "Run a 24h simulation first to pin Scenario A baseline." });
      return;
    }
    const lineCnt = transitSnapshot?.lines.length ?? 0;
    const label = lineCnt === 0 ? "Car Baseline A" : `Scenario A (${lineCnt} lines)`;
    try {
      const pinned = await api.pinScenarioBaseline(label, econParams);
      set({ pinnedBaselineName: pinned, scenarioDiff: null, error: null });
      await get().refreshScenarioDiff();
    } catch (err) {
      set({ error: String(err) });
    }
  },

  clearBaselineA: async () => {
    await api.clearScenarioBaseline();
    set({ pinnedBaselineName: null, scenarioDiff: null });
  },

  refreshScenarioDiff: async () => {
    if (!get().pinnedBaselineName || !get().simResult) return;
    try {
      const diff = await api.getScenarioDiff(get().econParams);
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
      set({ loadedPolicy: sum, useRlPolicy: true, error: null });
    } catch (err) {
      set({ error: String(err) });
    }
  },

  unloadPolicy: async () => {
    try {
      await api.clearRlPolicy();
      set({ loadedPolicy: null, useRlPolicy: false, error: null });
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

  setUseRlPolicy: (use) => set({ useRlPolicy: use }),

  setSelectionMode: (active) =>
    set({ selectionMode: active, editorTool: active ? "inspect" : get().editorTool }),
  setSelectedBbox: (bbox) => set({ selectedBbox: bbox }),
  setCityNameInput: (name) => set({ cityNameInput: name }),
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
}));
