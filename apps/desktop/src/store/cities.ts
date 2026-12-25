import * as api from "../ipc/client";
import type { CachedCitySummary, IngestProgress, LoadedCityPayload, RoadColorMode } from "../ipc/types";
import { centerOf } from "../utils/bbox";
import type { Slice } from "./appStore";
import { emptySession } from "./session";

export interface CitySlice {
  cachedCities: CachedCitySummary[];
  isBrowserPreview: boolean;
  cityNameInput: string;
  cityNameManual: boolean;
  fetchDem: boolean;
  includeBuildings: boolean;
  isIngesting: boolean;
  ingestProgress: IngestProgress | null;

  refreshCities: () => Promise<void>;
  loadInstantDemoCity: () => Promise<void>;
  loadCachedCity: (cityId: string) => Promise<void>;
  deleteCachedCity: (cityId: string) => Promise<void>;
  runOverpassIngest: () => Promise<void>;
  runPbfIngest: () => Promise<void>;
  cancelCurrentIngest: () => Promise<void>;
  setIngestProgress: (p: IngestProgress | null) => void;
  setCityNameInput: (name: string) => void;
  setFetchDem: (v: boolean) => void;
  setIncludeBuildings: (v: boolean) => void;
}

const NO_BACKEND =
  "The simulation engine is not available in the browser. Start the app with `npm run tauri dev`.";
const DEFAULT_POPULATION = 60_000;

/** True if the city was imported without elevation data, so that all streets are flat. */
export function hasNoElevation(city: LoadedCityPayload): boolean {
  return city.meta.source.endsWith(" without elevation");
}

/** Number of new lines to search for in a city of this size. */
function usualLineCount(areaKm2: number): number {
  return Math.max(6, Math.min(20, Math.round(Math.sqrt(Math.max(1, areaKm2)) * 2.1)));
}

export const citySlice: Slice<CitySlice> = (set, get) => {
  /** Loads or imports a city and shows it. Returns null if that failed. */
  const open = async (
    progress: IngestProgress,
    load: () => Promise<LoadedCityPayload>,
    colorMode: RoadColorMode = "roadClass",
  ): Promise<LoadedCityPayload | null> => {
    set({ error: null, isIngesting: true, ingestProgress: progress });
    try {
      const city = await load();
      const [roadBuffers, network] = await Promise.all([
        api.getRoadsBinary(),
        api.getTransitNetwork(),
      ]);
      set({
        ...emptySession,
        activeCity: city,
        roadBuffers,
        transitSnapshot: network,
        bikeAccessEnabled: network.bike_access_enabled,
        parkAndRideEnabled: network.park_and_ride_enabled,
        simPopulation: city.stats.estimated_population || DEFAULT_POPULATION,
        optMaxNewLines: usualLineCount(city.meta.area_km2),
        cityNameManual: false,
        colorMode,
        selectedBbox: city.meta.bbox,
        draftBbox: null,
        selectionMode: false,
        isIngesting: false,
        ingestProgress: null,
        cameraJumpTarget: { ...centerOf(city.meta.bbox), zoom: 13, nonce: Date.now() },
      });
      return city;
    } catch (err) {
      set({ error: String(err), isIngesting: false, ingestProgress: null });
      return null;
    }
  };

  const importCity = async (progress: IngestProgress, load: () => Promise<LoadedCityPayload>) => {
    const { fetchDem } = get();
    const city = await open(progress, load);
    if (!city) return;
    await get().refreshCities();
    if (fetchDem && hasNoElevation(city)) {
      set({
        error: "The elevation data could not be loaded, so all streets are flat. Import the area again later.",
      });
    }
  };

  return {
    cachedCities: [],
    isBrowserPreview: !api.isTauriRuntime(),
    cityNameInput: "Selected Zone",
    cityNameManual: false,
    fetchDem: true,
    includeBuildings: true,
    isIngesting: false,
    ingestProgress: null,

    refreshCities: async () => {
      if (!api.isTauriRuntime()) return;
      try {
        set({ cachedCities: await api.listCities() });
      } catch (err) {
        set({ error: String(err) });
      }
    },

    loadInstantDemoCity: async () => {
      if (!api.isTauriRuntime()) {
        set({ error: NO_BACKEND });
        return;
      }
      const progress = { stage: "Preparing", fraction: 0.4, message: "Building the demo city" };
      if (await open(progress, api.loadDemoCity, "grade")) await get().refreshCities();
    },

    loadCachedCity: async (cityId) => {
      const progress = { stage: "Loading", fraction: 0.5, message: "Reading the saved city" };
      await open(progress, () => api.loadCity(cityId));
    },

    deleteCachedCity: async (cityId) => {
      try {
        await api.deleteCity(cityId);
        if (get().activeCity?.meta.id === cityId) set(emptySession);
        await get().refreshCities();
      } catch (err) {
        set({ error: String(err) });
      }
    },

    runOverpassIngest: async () => {
      const { selectedBbox: bbox, cityNameInput, fetchDem, includeBuildings } = get();
      if (!bbox) {
        set({ error: "Draw a box on the map first." });
        return;
      }
      const name = cityNameInput.trim() || "Untitled City";
      const progress = { stage: "Preparing", fraction: 0.02, message: "Asking Overpass for the area" };
      await importCity(progress, () => api.fetchCityBbox({ name, bbox, fetchDem, includeBuildings }));
    },

    runPbfIngest: async () => {
      const { selectedBbox: bbox, cityNameInput, fetchDem } = get();
      if (!bbox) {
        set({ error: "Draw a box on the map before importing a .osm.pbf file." });
        return;
      }
      const pbfPath = await api.pickPbfFile();
      if (!pbfPath) return;
      const name = cityNameInput.trim() || "PBF City";
      const progress = { stage: "ParsingPbf", fraction: 0.05, message: "Reading the .osm.pbf file" };
      await importCity(progress, () => api.importCityPbf({ name, pbfPath, bbox, fetchDem }));
    },

    cancelCurrentIngest: () => api.cancelIngest(),
    setIngestProgress: (ingestProgress) =>
      set((s) => (s.isIngesting ? { ingestProgress } : s)),
    setCityNameInput: (name) =>
      set({ cityNameInput: name, cityNameManual: name.trim().length > 0 }),
    setFetchDem: (fetchDem) => set({ fetchDem }),
    setIncludeBuildings: (includeBuildings) => set({ includeBuildings }),
  };
};
