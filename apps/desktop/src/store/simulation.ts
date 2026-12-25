import * as api from "../ipc/client";
import type { SimProgress, SimulationPayload, TransitNetworkSnapshotDto } from "../ipc/types";
import type { AppStore, Slice } from "./appStore";
import { inputsChanged } from "./changes";
import { MAX_POPULATION, populationWithBrushes } from "./demand";

export interface SimulationSlice {
  simIters: number;
  pointQueues: boolean;
  maxVisualTrips: number;
  /** Counts changes of the inputs, to notice those made during a run. */
  simInputEpoch: number;

  run24hSimulation: () => Promise<void>;
  cancelCurrentSimulation: () => Promise<void>;
  setSimIters: (iterations: number) => void;
  setPointQueues: (enabled: boolean) => void;
  setMaxVisualTrips: (n: number) => void;
  setSimProgress: (p: SimProgress | null) => void;
}

/** Commuters from outside the city, as a share of its residents. */
export const EXTERNAL_COMMUTER_SHARE = 0.14;
/** The same seed for all runs, so that the optimizer can use the simulated day. */
export const SEED = 42;
/** Playback starts in the morning peak. */
const PLAYBACK_START_S = 7.75 * 3600;

/** The network with the fleet that the simulated day needed. */
function withSimulatedFleet(
  network: TransitNetworkSnapshotDto | null,
  result: SimulationPayload,
): TransitNetworkSnapshotDto | null {
  if (!network) return null;
  const fleet = new Map(
    result.verified_fleet.map(([id, peak_fleet, total_fleet, one_way_time_min]) => [
      id,
      { peak_fleet, total_fleet, one_way_time_min },
    ]),
  );
  return {
    ...network,
    validation: result.verified_validation,
    lines: network.lines.map((line) => ({ ...line, ...fleet.get(line.id) })),
  };
}

/** Requests a day with the current settings. */
function requestDay(s: AppStore): Promise<SimulationPayload> {
  const { include_farebox_revenue, fare_per_boarding_usd } = s.econParams;
  return api.runSimulation({
    population: s.simPopulation,
    equilibriumIters: s.simIters,
    pointQueues: s.pointQueues,
    externalCommuterShare: EXTERNAL_COMMUTER_SHARE,
    seed: SEED,
    maxVisualTrips: s.maxVisualTrips,
    transitFareUsd: include_farebox_revenue ? fare_per_boarding_usd : 0,
    cordonEnabled: s.cordonEnabled,
    cordonRadiusM: s.cordonRadiusM,
    cordonTollUsd: s.cordonTollUsd,
  });
}

/** A day with cars only and without other measures is what later runs are compared with. */
function isNaturalBaseline(s: AppStore): boolean {
  return (
    !s.simStale &&
    !s.pinnedBaselineName &&
    !s.userClearedBaseline &&
    !s.cordonEnabled &&
    s.demandBrushes.length === 0 &&
    (s.transitSnapshot?.lines.length ?? 0) === 0
  );
}

export const simulationSlice: Slice<SimulationSlice> = (set, get) => ({
  simIters: 5,
  pointQueues: true,
  maxVisualTrips: 32_000,
  simInputEpoch: 0,

  run24hSimulation: async () => {
    const start = get();
    const { activeCity } = start;
    if (!activeCity) {
      set({ error: "Open a city before running the simulation." });
      return;
    }
    const cityChanged = () => get().activeCity !== activeCity;
    set({
      error: null,
      isSimulating: true,
      isPlaying: false,
      simProgress: {
        iteration: 0,
        total_iterations: start.simIters,
        fraction: 0.01,
        message: "Starting the simulation",
      },
    });
    try {
      const result = await requestDay(start);
      if (cityChanged()) return;
      const [edgeLoads, trajectories] = await Promise.all([
        api.getEdgeLoadsBinary(result.run_id),
        api.getTrajectoriesBinary(result.run_id),
      ]);
      if (cityChanged()) return;

      set((s) => {
        const outdated = s.simInputEpoch !== start.simInputEpoch;
        const showsChange = s.colorMode === "delta" && s.baselineEdgeLoads !== null;
        return {
          simResult: result,
          simStale: outdated,
          transitSnapshot: outdated
            ? s.transitSnapshot
            : withSimulatedFleet(s.transitSnapshot, result),
          simRunProvenance: {
            population: Math.min(
              MAX_POPULATION,
              populationWithBrushes(start.simPopulation, start.demandBrushes),
            ),
            cordonEnabled: start.cordonEnabled,
            cordonTollUsd: start.cordonTollUsd,
            cordonRadiusM: start.cordonRadiusM,
            brushCount: start.demandBrushes.length,
            transitSnapshot: withSimulatedFleet(start.transitSnapshot, result),
          },
          edgeLoads,
          trajectories,
          economicsSummaryRunId: null,
          // Links and agents belong to the previous day.
          selectLinkResult: null,
          inspectedAgent: null,
          followAgent: false,
          isSimulating: false,
          simProgress: null,
          colorMode: showsChange ? "delta" : "congestion",
          simTimeSec: PLAYBACK_START_S,
          isPlaying: true,
        };
      });
      if (isNaturalBaseline(get())) await get().pinCurrentAsBaselineA();
      else await get().refreshScenarioDiff();
      await get().refreshEconomics();
    } catch (err) {
      if (!cityChanged()) set({ error: String(err), isSimulating: false, simProgress: null });
    }
  },

  cancelCurrentSimulation: () => api.cancelSimulation(),
  setSimIters: (simIters) => set((s) => ({ simIters, ...inputsChanged(s) })),
  setPointQueues: (pointQueues) => set((s) => ({ pointQueues, ...inputsChanged(s) })),
  setMaxVisualTrips: (n) =>
    set({ maxVisualTrips: Math.max(4_000, Math.min(150_000, Math.round(n))) }),
  setSimProgress: (simProgress) => set((s) => (s.isSimulating ? { simProgress } : s)),
});
