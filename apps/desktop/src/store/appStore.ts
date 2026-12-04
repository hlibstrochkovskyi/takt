import { create } from "zustand";
import type { DecodedRoadBuffers } from "../ipc/binary";
import * as api from "../ipc/client";
import type {
  BBox,
  CachedCitySummary,
  ElevationSample,
  IngestProgress,
  LoadedCityPayload,
  RoadColorMode,
} from "../ipc/types";

export interface LayerVisibility {
  roads: boolean;
  buildings3d: boolean;
  gateways: boolean;
  water: boolean;
  xray: boolean;
}

export interface HoverInfo extends ElevationSample {
  lon: number;
  lat: number;
}

interface AppStoreState {
  cachedCities: CachedCitySummary[];
  activeCity: LoadedCityPayload | null;
  roadBuffers: DecodedRoadBuffers | null;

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
    set({ error: null, isIngesting: true, ingestProgress: { stage: "Loading", fraction: 0.5, message: "Loading .city bundle..." } });
    try {
      const payload = await api.loadCity(cityId);
      const roadBuffers = await api.getRoadsBinary();
      const c = payload.meta.bbox;
      set({
        activeCity: payload,
        roadBuffers,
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
        set({ activeCity: null, roadBuffers: null });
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

  setSelectionMode: (active) => set({ selectionMode: active }),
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
