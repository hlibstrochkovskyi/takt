import * as api from "../ipc/client";
import type {
  EditorTool,
  GtfsImportDto,
  TransitLineDto,
  TransitMode,
  TransitNetworkSnapshotDto,
} from "../ipc/types";
import type { AppStore, Slice } from "./appStore";
import { inputsChanged, optInputsChanged, replacedNetwork } from "./changes";

export interface NetworkSlice {
  draftDedicatedLane: boolean;
  draftTspEnabled: boolean;
  draftLocked: boolean;
  depotMode: TransitMode;

  setEditorTool: (tool: EditorTool) => void;
  addDraftWaypoint: (lon: number, lat: number) => void;
  undoDraftWaypoint: () => void;
  clearDraftWaypoints: () => void;
  setDraftDedicatedLane: (v: boolean) => void;
  setDraftTspEnabled: (v: boolean) => void;
  setDraftLocked: (v: boolean) => void;
  setDepotMode: (mode: TransitMode) => void;
  commitDraftLine: () => Promise<void>;
  buildLineFromSelectLink: (mode: TransitMode) => Promise<void>;
  placeDepotAt: (lon: number, lat: number) => Promise<void>;
  toggleLineLock: (lineId: number, locked: boolean) => Promise<void>;
  updateLineHeadway: (lineId: number, peakHeadwayS: number) => Promise<void>;
  toggleLineDedicated: (lineId: number, dedicated: boolean) => Promise<void>;
  removeTransitLine: (lineId: number) => Promise<void>;
  removeDepot: (depotId: number) => Promise<void>;
  clearTransitNetwork: () => Promise<void>;
  importGtfs: () => Promise<void>;
  importOsmTransit: () => Promise<void>;
  setTransitAccess: (patch: { bike?: boolean; pnr?: boolean }) => Promise<void>;
}

const DRAWN_MODES: Partial<Record<EditorTool, TransitMode>> = {
  draw_metro: "Metro",
  draw_tram: "Tram",
  draw_brt: "Brt",
  draw_bus: "Bus",
};
const NAME_PREFIX: Record<TransitMode, string> = { Metro: "M", Tram: "T", Brt: "BRT", Bus: "B" };
const DEPOT_VEHICLES: Record<TransitMode, number> = { Metro: 24, Tram: 30, Brt: 40, Bus: 40 };

/** The first free name after those in use, such as "T4". */
function nextLineName(mode: TransitMode, lines: TransitLineDto[]): string {
  const prefix = NAME_PREFIX[mode];
  const pattern = new RegExp(`^${prefix}(\\d+)`);
  const used = lines.map((line) => Number(pattern.exec(line.name)?.[1] ?? 0));
  return `${prefix}${Math.max(0, ...used) + 1}`;
}

export const networkSlice: Slice<NetworkSlice> = (set, get) => {
  // Numbers the changes of access to transit, so that only the answer to the latest counts.
  let latestAccess = 0;
  let accessWrites: Promise<unknown> = Promise.resolve();

  /** Changes the network and marks earlier results as outdated. */
  const edit = async (
    change: () => Promise<TransitNetworkSnapshotDto>,
    also: (snapshot: TransitNetworkSnapshotDto, s: AppStore) => Partial<AppStore> = () => ({}),
  ): Promise<TransitNetworkSnapshotDto | null> => {
    const { activeCity } = get();
    if (!activeCity) return null;
    try {
      const snapshot = await change();
      if (get().activeCity !== activeCity) return null;
      set((s) => ({
        transitSnapshot: snapshot,
        appliedParetoId: null,
        ...inputsChanged(s),
        ...also(snapshot, s),
        error: null,
      }));
      void get().refreshEconomics();
      return snapshot;
    } catch (err) {
      if (get().activeCity === activeCity) set({ error: String(err) });
      return null;
    }
  };

  const importNetwork = async (
    request: () => Promise<GtfsImportDto>,
    describe: (result: GtfsImportDto) => string,
  ) => {
    let message = "";
    const change = async () => {
      const result = await request();
      message = describe(result);
      return result.snapshot;
    };
    await edit(change, (snapshot) => {
      latestAccess++;
      return { ...replacedNetwork(snapshot), gtfsStatusMessage: message };
    });
  };

  return {
    draftDedicatedLane: true,
    draftTspEnabled: true,
    draftLocked: false,
    depotMode: "Metro",

    setEditorTool: (tool) =>
      set((s) => ({
        editorTool: tool,
        selectionMode: false,
        draftWaypoints: s.editorTool === tool ? s.draftWaypoints : [],
      })),
    addDraftWaypoint: (lon, lat) =>
      set((s) => ({ draftWaypoints: [...s.draftWaypoints, [lon, lat]] })),
    undoDraftWaypoint: () => set((s) => ({ draftWaypoints: s.draftWaypoints.slice(0, -1) })),
    clearDraftWaypoints: () => set({ draftWaypoints: [] }),
    setDraftDedicatedLane: (draftDedicatedLane) => set({ draftDedicatedLane }),
    setDraftTspEnabled: (draftTspEnabled) => set({ draftTspEnabled }),
    setDraftLocked: (draftLocked) => set({ draftLocked }),
    setDepotMode: (depotMode) => set({ depotMode }),

    commitDraftLine: async () => {
      const s = get();
      const mode = DRAWN_MODES[s.editorTool];
      if (!mode || s.draftWaypoints.length < 2) return;
      const line = {
        name: nextLineName(mode, s.transitSnapshot?.lines ?? []),
        mode,
        waypointsLonLat: s.draftWaypoints,
        dedicatedLane: mode === "Brt" || (mode === "Tram" && s.draftDedicatedLane),
        tspEnabled: (mode === "Tram" || mode === "Brt") && s.draftTspEnabled,
        locked: s.draftLocked,
      };
      const snapshot = await edit(
        () => api.addTransitLine(line),
        () => ({ draftWaypoints: [], editorTool: "inspect" }),
      );
      const created = snapshot?.lines.at(-1);
      if (created) void get().selectLineForProfile(created.id);
    },

    buildLineFromSelectLink: async (mode) => {
      const { selectLinkResult, transitSnapshot } = get();
      const corridor = selectLinkResult?.suggested_corridor_lonlat ?? [];
      if (corridor.length < 2) return;
      const ownLane = mode === "Brt" || mode === "Tram";
      const line = {
        name: `${nextLineName(mode, transitSnapshot?.lines ?? [])} (Relief)`,
        mode,
        waypointsLonLat: corridor,
        dedicatedLane: ownLane,
        tspEnabled: ownLane,
        locked: false,
      };
      await edit(() => api.addTransitLine(line), () => ({ selectLinkResult: null }));
    },

    placeDepotAt: async (lon, lat) => {
      const { depotMode: mode, transitSnapshot } = get();
      const name = `${mode} Depot #${(transitSnapshot?.depots.length ?? 0) + 1}`;
      await edit(() =>
        api.addDepot({ name, mode, lon, lat, capacityVehicles: DEPOT_VEHICLES[mode] }),
      );
    },

    toggleLineLock: async (lineId, locked) => {
      try {
        const transitSnapshot = await api.updateTransitLine({ lineId, locked });
        // Locks only matter for the optimizer. A simulated day stays valid.
        set((s) => ({ transitSnapshot, ...optInputsChanged(s), error: null }));
      } catch (err) {
        set({ error: String(err) });
      }
    },

    updateLineHeadway: async (lineId, peakHeadwayS) => {
      const offpeakHeadwayS = Math.round(peakHeadwayS * 1.5);
      await edit(() => api.updateTransitLine({ lineId, peakHeadwayS, offpeakHeadwayS }));
    },

    toggleLineDedicated: async (lineId, dedicatedLane) => {
      await edit(() => api.updateTransitLine({ lineId, dedicatedLane }));
    },

    removeTransitLine: async (lineId) => {
      await edit(
        () => api.deleteTransitLine(lineId),
        (_, s) =>
          s.selectedLineId === lineId ? { selectedLineId: null, selectedLineProfile: null } : {},
      );
    },

    removeDepot: async (depotId) => {
      await edit(() => api.deleteDepot(depotId));
    },

    clearTransitNetwork: async () => {
      await edit(api.clearTransit, (snapshot) => {
        latestAccess++;
        return { ...replacedNetwork(snapshot), gtfsStatusMessage: null };
      });
    },

    importGtfs: async () => {
      const { activeCity } = get();
      if (!activeCity) {
        set({ error: "Open a city before importing GTFS." });
        return;
      }
      const path = await api.pickGtfsFile();
      const s = get();
      if (!path || s.activeCity !== activeCity || s.isOptimizing || s.isImportingOsm) return;
      await importNetwork(
        () => api.importGtfsZip(path),
        (r) =>
          `Imported ${r.imported_lines} lines (${r.imported_stops} stops, ${r.skipped_routes} skipped)`,
      );
    },

    importOsmTransit: async () => {
      const { activeCity, isImportingOsm, isOptimizing } = get();
      if (!activeCity) {
        set({ error: "Open a city before importing its transit lines." });
        return;
      }
      if (isImportingOsm || isOptimizing) return;
      set({
        isImportingOsm: true,
        error: null,
        gtfsStatusMessage: "Loading tram and rail lines from OpenStreetMap",
      });
      await importNetwork(
        api.importOsmTransit,
        (r) => `Imported ${r.imported_lines} existing OSM lines (${r.imported_stops} stops, locked)`,
      );
      if (get().activeCity !== activeCity) return;
      set((s) => ({
        isImportingOsm: false,
        gtfsStatusMessage: s.error ? null : s.gtfsStatusMessage,
      }));
    },

    setTransitAccess: async (patch) => {
      const { activeCity, bikeAccessEnabled, parkAndRideEnabled } = get();
      if (!activeCity) return;
      const bike = patch.bike ?? bikeAccessEnabled;
      const pnr = patch.pnr ?? parkAndRideEnabled;
      const id = ++latestAccess;
      const outdated = () => id !== latestAccess || get().activeCity !== activeCity;
      // Shown before the answer, so that the other switch does not undo this one.
      set({ bikeAccessEnabled: bike, parkAndRideEnabled: pnr });
      try {
        // One request after the other, otherwise the backend could end up with the older one.
        const write = accessWrites.then(() =>
          outdated() ? null : api.setTransitAccessOptions(bike, pnr),
        );
        accessWrites = write.catch(() => null);
        const snapshot = await write;
        if (!snapshot || outdated()) return;
        set((s) => ({
          transitSnapshot: snapshot,
          bikeAccessEnabled: snapshot.bike_access_enabled,
          parkAndRideEnabled: snapshot.park_and_ride_enabled,
          appliedParetoId: null,
          ...inputsChanged(s),
          error: null,
        }));
      } catch (err) {
        if (outdated()) return;
        const { transitSnapshot } = get();
        set({
          bikeAccessEnabled: transitSnapshot?.bike_access_enabled ?? false,
          parkAndRideEnabled: transitSnapshot?.park_and_ride_enabled ?? false,
          error: String(err),
        });
      }
    },
  };
};
