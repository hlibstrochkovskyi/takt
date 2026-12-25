import * as api from "../ipc/client";
import type {
  ObjectiveWeights,
  OptimizationPayloadDto,
  OptimizerProgress,
  PolicySummary,
  TransitMode,
} from "../ipc/types";
import type { AppStore, Slice } from "./appStore";
import { inputsChanged, optInputsChanged, replacedNetwork, simInputsChanged } from "./changes";
import { EXTERNAL_COMMUTER_SHARE, SEED } from "./simulation";

export interface OptimizerSlice {
  optimizerOpen: boolean;
  optAllowedModes: TransitMode[];
  optMaxNewLines: number;
  optIterations: number;
  /** Simulate a full day with every proposal of the optimizer. */
  optVerify: boolean;
  optWeights: ObjectiveWeights;
  /** Counts changes of the inputs, to notice those made during a run. */
  optInputEpoch: number;
  cordonEnabled: boolean;
  cordonRadiusM: number;
  cordonTollUsd: number;
  loadedPolicy: PolicySummary | null;
  useRlPolicy: boolean;

  setOptimizerOpen: (open: boolean) => void;
  toggleOptMode: (mode: TransitMode) => void;
  setOptMaxNewLines: (n: number) => void;
  setOptIterations: (n: number) => void;
  setOptVerify: (on: boolean) => void;
  setOptWeight: (key: keyof ObjectiveWeights, value: number) => void;
  setOptProgress: (p: OptimizerProgress | null) => void;
  setCordonEnabled: (v: boolean) => void;
  setCordonRadiusM: (radius: number) => void;
  setCordonTollUsd: (toll: number) => void;
  runLockAndOptimize: () => Promise<void>;
  cancelCurrentOptimizer: () => Promise<void>;
  applyParetoAlt: (solutionId: number) => Promise<void>;
  restorePreOptimizerNetwork: () => Promise<void>;
  loadPolicyFromDisk: () => Promise<void>;
  unloadPolicy: () => Promise<void>;
  hydrateRlPolicyStatus: () => Promise<void>;
  setUseRlPolicy: (use: boolean) => void;
}

const PROPOSALS = 4;
const notOptimizing = { isOptimizing: false, optProgress: null, optPreviewLines: [] };

/** Searches for lines with the current settings. */
function requestProposals(s: AppStore): Promise<OptimizationPayloadDto> {
  return api.runOptimizer({
    population: s.simPopulation,
    externalCommuterShare: EXTERNAL_COMMUTER_SHARE,
    econ: s.econParams,
    weights: s.optWeights,
    allowedModes: s.optAllowedModes,
    maxNewLines: s.optMaxNewLines,
    maxIterations: s.optIterations,
    pointQueues: s.pointQueues,
    equilibriumIters: s.simIters,
    paretoCount: PROPOSALS,
    seed: SEED,
    useRlPolicy: s.useRlPolicy && s.loadedPolicy !== null,
    verify: s.optVerify,
    cordonEnabled: s.cordonEnabled,
    cordonRadiusM: s.cordonRadiusM,
    cordonTollUsd: s.cordonTollUsd,
  });
}

export const optimizerSlice: Slice<OptimizerSlice> = (set, get) => {
  const change = (patch: Partial<AppStore>) => set((s) => ({ ...patch, ...optInputsChanged(s) }));
  const changeCordon = (patch: Partial<AppStore>) =>
    set((s) => ({ ...patch, ...(s.cordonEnabled ? inputsChanged(s) : {}) }));

  return {
    optimizerOpen: false,
    optAllowedModes: ["Bus", "Brt", "Tram", "Metro"],
    optMaxNewLines: 10,
    optIterations: 48,
    optVerify: true,
    optWeights: {
      travel_time: 0.3,
      transit_share: 0.25,
      npv_cost: 0.2,
      equity_p90: 0.15,
      co2_reduction: 0.1,
    },
    optInputEpoch: 0,
    cordonEnabled: false,
    cordonRadiusM: 1200,
    cordonTollUsd: 8,
    loadedPolicy: null,
    useRlPolicy: true,

    setOptimizerOpen: (open) =>
      set((s) => ({ optimizerOpen: open, rightPanelOpen: open || s.rightPanelOpen })),
    toggleOptMode: (mode) => {
      const { optAllowedModes: modes } = get();
      const others = modes.filter((m) => m !== mode);
      if (others.length === 0) return;
      change({ optAllowedModes: others.length < modes.length ? others : [...modes, mode] });
    },
    setOptMaxNewLines: (optMaxNewLines) => change({ optMaxNewLines }),
    setOptIterations: (optIterations) => change({ optIterations }),
    setOptVerify: (optVerify) => set({ optVerify }),
    setOptWeight: (key, value) => change({ optWeights: { ...get().optWeights, [key]: value } }),
    setOptProgress: (optProgress) =>
      set((s) => {
        if (!s.isOptimizing) return s;
        // Without new preview lines, those on the map stay.
        return { optProgress, optPreviewLines: optProgress?.preview_lines ?? s.optPreviewLines };
      }),
    setCordonEnabled: (cordonEnabled) => set((s) => ({ cordonEnabled, ...inputsChanged(s) })),
    setCordonRadiusM: (cordonRadiusM) => changeCordon({ cordonRadiusM }),
    setCordonTollUsd: (cordonTollUsd) => changeCordon({ cordonTollUsd }),

    runLockAndOptimize: async () => {
      const start = get();
      const { activeCity } = start;
      if (start.isImportingOsm || start.isOptimizing) return;
      if (!activeCity) {
        set({ error: "Open a city before running the optimizer." });
        return;
      }
      set({
        error: null,
        isOptimizing: true,
        optStale: false,
        optPreviewLines: [],
        optProgress: {
          iteration: 0,
          total_iterations: start.optIterations,
          evaluated_candidates: 0,
          pareto_size: 0,
          best_score: 0,
          fraction: 0.02,
          message: "Starting the search",
        },
      });
      try {
        const optResult = await requestProposals(start);
        if (get().activeCity !== activeCity) return;
        set((s) => ({
          ...notOptimizing,
          optResult,
          optStale: s.optInputEpoch !== start.optInputEpoch,
          appliedParetoId: null,
        }));
      } catch (err) {
        if (get().activeCity !== activeCity) return;
        set((s) => ({
          ...notOptimizing,
          // The previous proposals are still there and fit as well as before.
          optStale: s.optResult !== null && (start.optStale || s.optInputEpoch !== start.optInputEpoch),
          error: String(err),
        }));
      }
    },

    cancelCurrentOptimizer: () => api.cancelOptimizer(),

    applyParetoAlt: async (solutionId) => {
      const { activeCity, optStale } = get();
      if (optStale) return;
      try {
        const { snapshot, economics } = await api.applyParetoSolution(solutionId);
        if (get().activeCity !== activeCity) return;
        set((s) => ({
          ...replacedNetwork(snapshot),
          economicsSummary: economics,
          economicsSummaryRunId: null,
          appliedParetoId: solutionId,
          ...simInputsChanged(s),
          error: null,
        }));
      } catch (err) {
        set({ error: String(err) });
      }
    },

    restorePreOptimizerNetwork: async () => {
      const { activeCity } = get();
      try {
        const snapshot = await api.restorePreOptimizerNetwork();
        if (get().activeCity !== activeCity) return;
        set((s) => ({
          ...replacedNetwork(snapshot),
          appliedParetoId: null,
          ...simInputsChanged(s),
          error: null,
        }));
        void get().refreshEconomics();
      } catch (err) {
        set({ error: String(err) });
      }
    },

    loadPolicyFromDisk: async () => {
      try {
        const path = await api.pickPolicyFile();
        if (!path) return;
        change({ loadedPolicy: await api.loadRlPolicy(path), useRlPolicy: true, error: null });
      } catch (err) {
        set({ error: String(err) });
      }
    },

    unloadPolicy: async () => {
      try {
        await api.clearRlPolicy();
        change({ loadedPolicy: null, useRlPolicy: false, error: null });
      } catch (err) {
        set({ error: String(err) });
      }
    },

    hydrateRlPolicyStatus: async () => {
      if (!api.isTauriRuntime()) return;
      const loadedPolicy = await api.getRlPolicyStatus();
      set((s) => ({ loadedPolicy, useRlPolicy: loadedPolicy !== null && s.useRlPolicy }));
    },

    setUseRlPolicy: (useRlPolicy) => change({ useRlPolicy }),
  };
};
