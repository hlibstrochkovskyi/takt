import * as api from "../ipc/client";
import type { EconParamsRequest } from "../ipc/types";
import { buildReportHtml } from "../utils/exportReport";
import type { Slice } from "./appStore";
import { inputsChanged, optInputsChanged } from "./changes";

/** Costs of the network and the comparison with a pinned simulation. */
export interface ScenarioSlice {
  econParams: EconParamsRequest;

  updateEconParams: (patch: Partial<EconParamsRequest>) => void;
  refreshEconomics: () => Promise<void>;
  pinCurrentAsBaselineA: () => Promise<void>;
  clearBaselineA: () => Promise<void>;
  refreshScenarioDiff: () => Promise<void>;
  exportCaseStudyReport: () => Promise<void>;
}

export const scenarioSlice: Slice<ScenarioSlice> = (set, get) => {
  let latestBaseline = 0;

  return {
    econParams: {
      realistic_budget: false,
      max_capex_m: 600,
      max_annual_opex_m: 45,
      horizon_years: 25,
      discount_rate: 0.04,
      fare_per_boarding_usd: 1.75,
      include_farebox_revenue: true,
    },

    updateEconParams: (patch) => {
      set((s) => {
        const econParams = { ...s.econParams, ...patch };
        const fareChanged =
          econParams.fare_per_boarding_usd !== s.econParams.fare_per_boarding_usd ||
          econParams.include_farebox_revenue !== s.econParams.include_farebox_revenue;
        return { econParams, ...(fareChanged ? inputsChanged(s) : optInputsChanged(s)) };
      });
      void get().refreshEconomics();
      void get().refreshScenarioDiff();
    },

    refreshEconomics: async () => {
      const { activeCity, econParams, simInputEpoch, simResult } = get();
      if (!activeCity) return;
      try {
        const economicsSummary = await api.evaluateTransitEconomics(econParams);
        const s = get();
        const outdated =
          s.activeCity !== activeCity ||
          s.econParams !== econParams ||
          s.simInputEpoch !== simInputEpoch ||
          s.simResult !== simResult;
        if (outdated) return;
        const economicsSummaryRunId = simResult && !s.simStale ? simResult.run_id : null;
        set({ economicsSummary, economicsSummaryRunId });
      } catch {
        // The city or the network changed. That change asks for the costs again.
      }
    },

    pinCurrentAsBaselineA: async () => {
      const { activeCity, simResult, simRunProvenance, edgeLoads, econParams } = get();
      if (!activeCity || !simResult) {
        set({ error: "Run a 24h simulation first to pin it as baseline A." });
        return;
      }
      const id = ++latestBaseline;
      const outdated = () =>
        id !== latestBaseline || get().activeCity !== activeCity || get().simResult !== simResult;
      const lines = simRunProvenance?.transitSnapshot?.lines.length ?? 0;
      const label = lines === 0 ? "Car Baseline A" : `Scenario A (${lines} lines)`;
      try {
        const pinnedBaselineName = await api.pinScenarioBaseline(label, econParams);
        if (outdated()) return;
        set({
          pinnedBaselineName,
          userClearedBaseline: false,
          baselineEdgeLoads: edgeLoads,
          scenarioDiff: null,
          error: null,
        });
        await get().refreshScenarioDiff();
      } catch (err) {
        if (!outdated()) set({ error: String(err) });
      }
    },

    clearBaselineA: async () => {
      latestBaseline++;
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
      const { pinnedBaselineName, simResult, simStale, activeCity, econParams } = get();
      if (!pinnedBaselineName || !simResult || !activeCity || simStale) return;
      const id = latestBaseline;
      try {
        const scenarioDiff = await api.getScenarioDiff(econParams);
        const s = get();
        const outdated =
          id !== latestBaseline ||
          s.activeCity !== activeCity ||
          s.simResult !== simResult ||
          s.econParams !== econParams ||
          s.simStale;
        if (!outdated) set({ scenarioDiff });
      } catch {
        // The baseline was unpinned or the inputs changed meanwhile.
      }
    },

    exportCaseStudyReport: async () => {
      const { activeCity: city, simResult: sim, simRunProvenance: run, ...s } = get();
      if (!city || !sim || !run) return;
      const html = buildReportHtml({
        city,
        sim,
        run,
        economics: s.economicsSummary,
        diff: s.scenarioDiff,
      });
      const name = city.meta.name.toLowerCase().replace(/[^a-z0-9]+/g, "-");
      const slug = name.replace(/^-|-$/g, "") || "city";
      try {
        await api.saveHtmlReportDialog(`takt-report-${slug}.html`, html);
      } catch (err) {
        set({ error: String(err) });
      }
    },
  };
};
