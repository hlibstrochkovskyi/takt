import { useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import {
  CheckCircle2,
  Coins,
  Cpu,
  Play,
  ShieldAlert,
  Sliders,
  Sparkles,
  X,
} from "lucide-react";
import type { ObjectiveWeights, ParetoAlternativeDto, TransitMode } from "../ipc/types";
import { useAppStore } from "../store/appStore";

function formatUsdM(val: number, decimals = 0, showPlus = false): string {
  const abs = Math.abs(val).toFixed(decimals);
  if (val < -1e-6) return `-$${abs}M`;
  if (showPlus && val > 1e-6) return `+$${abs}M`;
  return `$${abs}M`;
}

function ParetoFrontChart({
  alternatives,
  appliedId,
  onSelect,
}: {
  alternatives: ParetoAlternativeDto[];
  appliedId: number | null;
  onSelect: (id: number) => void;
}) {
  const [xAxis, setXAxis] = useState<"capex" | "npv">("capex");
  if (alternatives.length === 0) return null;
  const w = 310;
  const h = 116;
  const padL = 36;
  const padR = 14;
  const padT = 14;
  const padB = 22;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;

  const xVal = (a: ParetoAlternativeDto) =>
    xAxis === "capex"
      ? Math.max(0, a.economics.capex_total_m)
      : a.economics.npv_net_cost_m;
  const xs = alternatives.map(xVal);
  const shares = alternatives.map((a) => a.fast_metrics.transit_share_pct);

  const minX = Math.min(...xs);
  const maxX = Math.max(minX + 20, ...xs);
  const minSh = Math.max(0, Math.min(...shares) - 2);
  const maxSh = Math.max(minSh + 5, Math.max(...shares) + 2);

  const xOf = (v: number) => padL + ((v - minX) / (maxX - minX)) * plotW;
  const yOf = (v: number) => padT + ((maxSh - v) / (maxSh - minSh)) * plotH;
  const showBreakeven = xAxis === "npv" && minX < 0 && maxX > 0;

  const sorted = [...alternatives].sort((a, b) => xVal(a) - xVal(b));
  const polyPts = sorted
    .map((a) => `${xOf(xVal(a)).toFixed(1)},${yOf(a.fast_metrics.transit_share_pct).toFixed(1)}`)
    .join(" ");

  return (
    <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/70 p-2">
      <div className="mb-1 flex items-center justify-between text-[10px] text-zinc-400">
        <span>
          Pareto ({xAxis === "capex" ? "CAPEX $M" : "Net NPV $M"} vs Transit %)
        </span>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setXAxis(xAxis === "capex" ? "npv" : "capex")}
            className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[9px] text-sky-300 hover:bg-zinc-700"
          >
            {xAxis === "capex" ? "Show NPV" : "Show CAPEX"}
          </button>
          <span className="font-mono text-violet-300">{alternatives.length}</span>
        </div>
      </div>
      <svg viewBox={`0 0 ${w} ${h}`} className="w-full h-28 select-none">
        <line
          x1={padL}
          y1={padT + plotH}
          x2={w - padR}
          y2={padT + plotH}
          stroke="rgba(113,113,122,0.35)"
        />
        <line
          x1={padL}
          y1={padT}
          x2={padL}
          y2={padT + plotH}
          stroke="rgba(113,113,122,0.35)"
        />
        {showBreakeven && (
          <line
            x1={xOf(0)}
            y1={padT}
            x2={xOf(0)}
            y2={padT + plotH}
            stroke="rgba(52,211,153,0.45)"
            strokeDasharray="2 2"
          />
        )}
        <polyline
          fill="none"
          stroke="#a78bfa"
          strokeWidth={1.6}
          strokeDasharray="3 2"
          points={polyPts}
        />
        {alternatives.map((a) => {
          const cx = xOf(xVal(a));
          const cy = yOf(a.fast_metrics.transit_share_pct);
          const isApplied = appliedId === a.id;
          return (
            <g
              key={a.id}
              onClick={() => onSelect(a.id)}
              className="cursor-pointer"
            >
              <title>
                {`${a.label} · ${a.line_count} lines · CAPEX ${formatUsdM(a.economics.capex_total_m)} · Net Cost ${formatUsdM(a.economics.npv_net_cost_m)} · PT ${a.fast_metrics.transit_share_pct.toFixed(1)}% · Avg ${a.fast_metrics.avg_travel_time_min.toFixed(1)}m`}
              </title>
              <circle
                cx={cx}
                cy={cy}
                r={isApplied ? 6.5 : 5}
                fill={
                  isApplied
                    ? "#34d399"
                    : a.label.startsWith("Recommended")
                      ? "#a78bfa"
                      : "#38bdf8"
                }
                stroke="#09090b"
                strokeWidth={1.5}
              />
              <text
                x={cx}
                y={cy - 8}
                textAnchor="middle"
                fill="#e4e4e7"
                fontSize={8.5}
                fontFamily="monospace"
              >
                #{a.id}
              </text>
            </g>
          );
        })}
        <text
          x={padL}
          y={h - 5}
          fill="#71717a"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {formatUsdM(minX)}
        </text>
        <text
          x={w - padR}
          y={h - 5}
          textAnchor="end"
          fill="#71717a"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {formatUsdM(maxX)} {xAxis === "capex" ? "CAPEX" : "NPV"}
        </text>
        <text
          x={padL - 4}
          y={padT + 5}
          textAnchor="end"
          fill="#71717a"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {maxSh.toFixed(0)}%
        </text>
        <text
          x={padL - 4}
          y={padT + plotH}
          textAnchor="end"
          fill="#71717a"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {minSh.toFixed(0)}%
        </text>
      </svg>
    </div>
  );
}

export function OptimizerDock({ embedded = false }: { embedded?: boolean }) {
  const {
    activeCity,
    optimizerOpen,
    econParams,
    optAllowedModes,
    optMaxNewLines,
    optIterations,
    optWeights,
    isOptimizing,
    isSimulating,
    optProgress,
    optResult,
    appliedParetoId,
    transitSnapshot,
    loadedPolicy,
    useRlPolicy,
    cordonEnabled,
    cordonRadiusM,
    cordonTollUsd,
    setOptimizerOpen,
    updateEconParams,
    toggleOptMode,
    setOptMaxNewLines,
    setOptIterations,
    setOptWeight,
    setCordonEnabled,
    setCordonRadiusM,
    setCordonTollUsd,
    runLockAndOptimize,
    cancelCurrentOptimizer,
    applyParetoAlt,
    run24hSimulation,
    loadPolicyFromDisk,
    unloadPolicy,
    hydrateRlPolicyStatus,
    setUseRlPolicy,
  } = useAppStore(
    useShallow((s) => ({
      activeCity: s.activeCity,
      optimizerOpen: s.optimizerOpen,
      econParams: s.econParams,
      optAllowedModes: s.optAllowedModes,
      optMaxNewLines: s.optMaxNewLines,
      optIterations: s.optIterations,
      optWeights: s.optWeights,
      isOptimizing: s.isOptimizing,
      isSimulating: s.isSimulating,
      optProgress: s.optProgress,
      optResult: s.optResult,
      appliedParetoId: s.appliedParetoId,
      transitSnapshot: s.transitSnapshot,
      loadedPolicy: s.loadedPolicy,
      useRlPolicy: s.useRlPolicy,
      cordonEnabled: s.cordonEnabled,
      cordonRadiusM: s.cordonRadiusM,
      cordonTollUsd: s.cordonTollUsd,
      setOptimizerOpen: s.setOptimizerOpen,
      updateEconParams: s.updateEconParams,
      toggleOptMode: s.toggleOptMode,
      setOptMaxNewLines: s.setOptMaxNewLines,
      setOptIterations: s.setOptIterations,
      setOptWeight: s.setOptWeight,
      setCordonEnabled: s.setCordonEnabled,
      setCordonRadiusM: s.setCordonRadiusM,
      setCordonTollUsd: s.setCordonTollUsd,
      runLockAndOptimize: s.runLockAndOptimize,
      cancelCurrentOptimizer: s.cancelCurrentOptimizer,
      applyParetoAlt: s.applyParetoAlt,
      run24hSimulation: s.run24hSimulation,
      loadPolicyFromDisk: s.loadPolicyFromDisk,
      unloadPolicy: s.unloadPolicy,
      hydrateRlPolicyStatus: s.hydrateRlPolicyStatus,
      setUseRlPolicy: s.setUseRlPolicy,
    })),
  );

  useEffect(() => {
    if (embedded || optimizerOpen) {
      void hydrateRlPolicyStatus();
    }
  }, [embedded, optimizerOpen, hydrateRlPolicyStatus]);

  if (!activeCity || (!embedded && !optimizerOpen)) return null;

  const lockedCount =
    transitSnapshot?.lines.filter((l) => l.locked).length ?? 0;

  return (
    <div
      className={
        embedded
          ? "flex flex-col gap-2.5"
          : "pointer-events-auto flex max-h-full w-96 flex-col gap-2.5 overflow-y-auto rounded-xl border border-violet-500/40 bg-zinc-950/94 p-3 backdrop-blur-md shadow-2xl"
      }
    >
      <div className="flex items-center justify-between border-b border-zinc-800 pb-2">
        <div className="flex items-center gap-1.5">
          <Sparkles className="h-4 w-4 text-violet-400" />
          <h2 className="text-xs font-semibold uppercase tracking-wider text-violet-200">
            Lock &amp; Optimize Studio
          </h2>
          {lockedCount > 0 && (
            <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[9px] text-amber-300">
              {lockedCount} locked
            </span>
          )}
        </div>
        {!embedded && (
          <button
            onClick={() => setOptimizerOpen(false)}
            className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-white"
          >
            <X className="h-4 w-4" />
          </button>
        )}
      </div>

      {/* Budget & Economics Mode */}
      <div className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-2">
        <div className="flex items-center justify-between text-[11px]">
          <span className="flex items-center gap-1 font-medium text-zinc-300">
            <Coins className="h-3.5 w-3.5 text-amber-400" />
            Fiscal Mode
          </span>
          <div className="flex rounded-md bg-zinc-950 p-0.5 text-[10px]">
            <button
              onClick={() => updateEconParams({ realistic_budget: false })}
              className={`rounded px-2 py-0.5 font-medium ${
                !econParams.realistic_budget
                  ? "bg-violet-500 text-white"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Sandbox
            </button>
            <button
              onClick={() => updateEconParams({ realistic_budget: true })}
              className={`rounded px-2 py-0.5 font-medium ${
                econParams.realistic_budget
                  ? "bg-amber-500 text-zinc-950"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Budgeted
            </button>
          </div>
        </div>

        {econParams.realistic_budget && (
          <div className="space-y-1.5 text-[10px]">
            <div className="flex justify-between text-zinc-300">
              <span>Max CAPEX Ceiling</span>
              <span className="font-mono text-amber-300">
                ${econParams.max_capex_m.toFixed(0)}M
              </span>
            </div>
            <input
              type="range"
              min={40}
              max={3000}
              step={20}
              value={econParams.max_capex_m}
              onChange={(e) =>
                updateEconParams({ max_capex_m: Number(e.target.value) })
              }
              className="h-1.5 w-full accent-amber-400"
            />
            <div className="flex justify-between text-zinc-300">
              <span>Max Net Annual OPEX</span>
              <span className="font-mono text-amber-300">
                ${econParams.max_annual_opex_m.toFixed(0)}M/yr
              </span>
            </div>
            <input
              type="range"
              min={5}
              max={250}
              step={5}
              value={econParams.max_annual_opex_m}
              onChange={(e) =>
                updateEconParams({ max_annual_opex_m: Number(e.target.value) })
              }
              className="h-1.5 w-full accent-amber-400"
            />
          </div>
        )}

        <div className="grid grid-cols-2 gap-2 text-[10px]">
          <label className="space-y-0.5">
            <div className="flex justify-between text-zinc-400">
              <span>Fare ($/trip)</span>
              <span className="font-mono text-emerald-300">
                ${econParams.fare_per_boarding_usd.toFixed(2)}
              </span>
            </div>
            <input
              type="range"
              min={0}
              max={5}
              step={0.25}
              value={econParams.fare_per_boarding_usd}
              onChange={(e) =>
                updateEconParams({
                  fare_per_boarding_usd: Number(e.target.value),
                  include_farebox_revenue: Number(e.target.value) > 0,
                })
              }
              className="h-1.5 w-full accent-emerald-400"
            />
          </label>
          <label className="space-y-0.5">
            <div className="flex justify-between text-zinc-400">
              <span>NPV Horizon</span>
              <span className="font-mono text-sky-300">
                {econParams.horizon_years} yrs
              </span>
            </div>
            <input
              type="range"
              min={20}
              max={30}
              step={5}
              value={econParams.horizon_years}
              onChange={(e) =>
                updateEconParams({ horizon_years: Number(e.target.value) })
              }
              className="h-1.5 w-full accent-sky-400"
            />
          </label>
        </div>

        {/* Congestion Pricing Cordon Policy */}
        <div className="border-t border-zinc-800/80 pt-2 space-y-1.5">
          <div className="flex items-center justify-between text-[10px]">
            <span className="flex items-center gap-1 font-medium text-rose-300">
              <ShieldAlert className="h-3 w-3" />
              Congestion Pricing Cordon
            </span>
            <label className="flex items-center gap-1 cursor-pointer text-zinc-300">
              <input
                type="checkbox"
                checked={cordonEnabled}
                onChange={(e) => setCordonEnabled(e.target.checked)}
                className="accent-rose-500"
              />
              {cordonEnabled ? "Active" : "Off"}
            </label>
          </div>
          {cordonEnabled && (
            <div className="grid grid-cols-2 gap-2 text-[10px]">
              <label className="space-y-0.5">
                <div className="flex justify-between text-zinc-400">
                  <span>Car Toll</span>
                  <span className="font-mono text-rose-300">
                    ${cordonTollUsd.toFixed(0)}
                  </span>
                </div>
                <input
                  type="range"
                  min={2}
                  max={25}
                  step={1}
                  value={cordonTollUsd}
                  onChange={(e) => setCordonTollUsd(Number(e.target.value))}
                  className="h-1.5 w-full accent-rose-400"
                />
              </label>
              <label className="space-y-0.5">
                <div className="flex justify-between text-zinc-400">
                  <span>Radius</span>
                  <span className="font-mono text-rose-300">
                    {(cordonRadiusM / 1000).toFixed(1)} km
                  </span>
                </div>
                <input
                  type="range"
                  min={400}
                  max={3500}
                  step={100}
                  value={cordonRadiusM}
                  onChange={(e) => setCordonRadiusM(Number(e.target.value))}
                  className="h-1.5 w-full accent-rose-400"
                />
              </label>
            </div>
          )}
        </div>
      </div>

      {/* Allowed Modes & Search Budget */}
      <div className="space-y-2 text-[10px]">
        <div className="flex items-center justify-between">
          <span className="text-zinc-400 uppercase font-semibold">
            Allowed New Modes
          </span>
        </div>
        <div className="grid grid-cols-4 gap-1">
          {(["Bus", "Brt", "Tram", "Metro"] as TransitMode[]).map((m) => {
            const on = optAllowedModes.includes(m);
            return (
              <button
                key={m}
                onClick={() => toggleOptMode(m)}
                className={`rounded-md py-1 font-medium transition-colors ${
                  on
                    ? "bg-violet-500/25 border border-violet-500/60 text-violet-200"
                    : "bg-zinc-900 border border-zinc-800 text-zinc-500"
                }`}
              >
                {m === "Brt" ? "BRT" : m}
              </button>
            );
          })}
        </div>
        <div className="grid grid-cols-2 gap-2.5 pt-0.5">
          <label className="space-y-0.5">
            <div className="flex justify-between text-zinc-400">
              <span>Max New Lines</span>
              <span className="font-mono text-violet-300">{optMaxNewLines}</span>
            </div>
            <input
              type="range"
              min={2}
              max={10}
              step={1}
              value={optMaxNewLines}
              onChange={(e) => setOptMaxNewLines(Number(e.target.value))}
              className="h-1.5 w-full accent-violet-400"
            />
          </label>
          <label className="space-y-0.5">
            <div className="flex justify-between text-zinc-400">
              <span>Search Iters</span>
              <span className="font-mono text-violet-300">{optIterations}</span>
            </div>
            <input
              type="range"
              min={16}
              max={80}
              step={8}
              value={optIterations}
              onChange={(e) => setOptIterations(Number(e.target.value))}
              className="h-1.5 w-full accent-violet-400"
            />
          </label>
        </div>
      </div>

      {/* Objective Weights */}
      <div className="space-y-1 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-2 text-[10px]">
        <div className="flex items-center gap-1 font-semibold uppercase text-zinc-400">
          <Sliders className="h-3 w-3 text-sky-400" />
          Multi-Objective Weights
        </div>
        {(
          [
            ["travel_time", "Travel Time"],
            ["transit_share", "Transit Share"],
            ["npv_cost", "Low NPV Cost"],
            ["equity_p90", "Spatial Equity (P90)"],
            ["co2_reduction", "CO₂ Reduction"],
          ] as [keyof ObjectiveWeights, string][]
        ).map(([k, label]) => (
          <div key={k} className="flex items-center gap-2">
            <span className="w-28 text-zinc-400">{label}</span>
            <input
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={optWeights[k]}
              onChange={(e) => setOptWeight(k, Number(e.target.value))}
              className="h-1 flex-1 accent-sky-400"
            />
            <span className="w-7 text-right font-mono text-zinc-300">
              {Math.round(optWeights[k] * 100)}
            </span>
          </div>
        ))}
      </div>

      {/* RL Neural Policy Plug-in (.onnx / .json) */}
      <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-2 text-[10px]">
        <div className="flex items-center justify-between">
          <span className="flex items-center gap-1 font-semibold uppercase text-cyan-300">
            <Cpu className="h-3 w-3" />
            RL Policy Plug-in (ONNX / JSON)
          </span>
          <button
            disabled={isOptimizing}
            onClick={() => void loadPolicyFromDisk()}
            className="rounded border border-cyan-500/40 bg-cyan-950/50 px-1.5 py-0.5 text-[10px] font-medium text-cyan-200 hover:bg-cyan-900/60 disabled:opacity-40"
          >
            Load Model
          </button>
        </div>
        {loadedPolicy ? (
          <div className="flex items-center justify-between gap-2 rounded bg-zinc-950/70 px-2 py-1">
            <label className="flex items-center gap-1.5 text-zinc-200 cursor-pointer truncate">
              <input
                type="checkbox"
                disabled={isOptimizing}
                checked={useRlPolicy}
                onChange={(e) => setUseRlPolicy(e.target.checked)}
                className="accent-cyan-400"
              />
              <span className="truncate font-mono">
                {loadedPolicy.name} ({loadedPolicy.layer_dims.join("→")})
              </span>
            </label>
            <button
              disabled={isOptimizing}
              onClick={() => void unloadPolicy()}
              className="text-zinc-500 hover:text-rose-400 disabled:opacity-40 shrink-0"
              title="Unload RL policy"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        ) : (
          <p className="text-zinc-500">
            Optional: load a PyTorch/Python-trained{" "}
            <span className="font-mono text-zinc-400">.onnx</span> MLP policy for Hybrid RL + ALNS seeding.
          </p>
        )}
      </div>

      {/* Launch Button */}
      <button
        disabled={isOptimizing || isSimulating}
        onClick={() => void runLockAndOptimize()}
        className="flex w-full items-center justify-center gap-1.5 rounded-lg bg-violet-500 px-3 py-2 text-xs font-semibold text-white hover:bg-violet-400 disabled:opacity-40 transition-colors shadow-lg"
      >
        <Sparkles className="h-3.5 w-3.5" />
        {lockedCount > 0
          ? `Lock (${lockedCount}) & Optimize Pareto Front`
          : "Optimize Network & Generate Pareto Front"}
      </button>

      {isOptimizing && optProgress && (
        <div className="space-y-1 rounded-lg border border-violet-500/30 bg-zinc-900/90 p-2">
          <div className="flex items-center justify-between text-[10px]">
            <span className="text-violet-300 font-medium">
              {optProgress.evaluated_candidates} networks evaluated
            </span>
            <button
              onClick={() => void cancelCurrentOptimizer()}
              className="text-rose-400 hover:text-rose-300 uppercase font-semibold"
            >
              Cancel
            </button>
          </div>
          <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
            <div
              className="h-full bg-violet-400 transition-all duration-150"
              style={{ width: `${Math.round(optProgress.fraction * 100)}%` }}
            />
          </div>
          <p className="text-[10px] text-zinc-400 truncate">
            {optProgress.message}
          </p>
        </div>
      )}

      {/* Pareto Front Results */}
      {optResult && optResult.alternatives.length > 0 && (
        <div className="space-y-2 border-t border-zinc-800 pt-2">
          <div className="flex items-center justify-between text-[10px] text-zinc-400">
            <span className="truncate">
              {optResult.evaluated_candidates} tested ({optResult.feasible_candidates} feasible)
              {optResult.policy_name && (
                <span className="ml-1.5 rounded bg-cyan-950/70 px-1 py-0.5 font-mono text-[9px] text-cyan-300">
                  RL: {optResult.policy_name}
                </span>
              )}
            </span>
            <span className="font-mono text-emerald-300 shrink-0">
              {(optResult.duration_ms / 1000).toFixed(2)}s
            </span>
          </div>

          <ParetoFrontChart
            alternatives={optResult.alternatives}
            appliedId={appliedParetoId}
            onSelect={(id) => void applyParetoAlt(id)}
          />

          <div className="space-y-1.5">
            {optResult.alternatives.map((alt) => {
              const isApplied = appliedParetoId === alt.id;
              const co2SavedKt = alt.economics.annual_co2_saved_tons / 1000;
              const co2Neutral = Math.abs(co2SavedKt) < 0.05;
              const co2Class = co2Neutral
                ? "text-zinc-400"
                : co2SavedKt > 0
                  ? "text-emerald-300"
                  : "text-rose-300";
              const co2Text = co2Neutral
                ? "0.0kt CO₂"
                : co2SavedKt > 0
                  ? `-${co2SavedKt.toFixed(1)}kt CO₂`
                  : `+${Math.abs(co2SavedKt).toFixed(1)}kt CO₂`;
              return (
                <div
                  key={alt.id}
                  onClick={() => void applyParetoAlt(alt.id)}
                  className={`cursor-pointer rounded-lg border p-2 text-[11px] transition-colors ${
                    isApplied
                      ? "border-emerald-500/75 bg-emerald-950/35 shadow-sm shadow-emerald-950/50"
                      : "border-zinc-800 bg-zinc-900/60 hover:border-zinc-600 hover:bg-zinc-900/90"
                  }`}
                >
                  <div className="flex items-center justify-between gap-1">
                    <span className="font-semibold text-zinc-100 truncate">
                      #{alt.id} {alt.label}
                    </span>
                    <div className="flex items-center gap-1 shrink-0">
                      {alt.is_feasible && alt.within_budget && (
                        <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                      )}
                      <span
                        className={`rounded px-2 py-0.5 text-[10px] font-semibold ${
                          isApplied
                            ? "bg-emerald-500 text-zinc-950"
                            : "bg-zinc-800 text-sky-300"
                        }`}
                      >
                        {isApplied ? "On Map" : "Show"}
                      </span>
                      {isApplied && (
                        <button
                          disabled={isSimulating}
                          onClick={(e) => {
                            e.stopPropagation();
                            void run24hSimulation();
                          }}
                          className="flex items-center gap-0.5 rounded bg-sky-500 px-1.5 py-0.5 text-[10px] font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-40"
                          title="Verify this Pareto network with full 24h Meso FIFO simulation"
                        >
                          <Play className="h-2.5 w-2.5" />
                          Verify 24h
                        </button>
                      )}
                    </div>
                  </div>

                  <div className="mt-1 grid grid-cols-3 gap-1 font-mono text-[10px]">
                    <span className="text-violet-300">
                      PT {alt.fast_metrics.transit_share_pct.toFixed(1)}%
                    </span>
                    <span className="text-sky-300">
                      Avg {alt.fast_metrics.avg_travel_time_min.toFixed(1)}m
                    </span>
                    <span className="text-right text-amber-300">
                      ${alt.economics.capex_total_m.toFixed(0)}M CAP
                    </span>
                    <span className="text-zinc-400">
                      {alt.line_count}L / {alt.depot_count}D
                    </span>
                    <span
                      className={co2Class}
                      title={
                        co2Neutral
                          ? "No net CO2 change"
                          : co2SavedKt > 0
                            ? "Net annual CO2 reduction vs baseline"
                            : "Net annual CO2 increase vs baseline (transit fleet exceeds displaced cars)"
                      }
                    >
                      {co2Text}
                    </span>
                    <span
                      className={`text-right ${
                        alt.economics.npv_net_cost_m <= 0
                          ? "text-emerald-300"
                          : "text-zinc-300"
                      }`}
                      title="Net discounted cost over horizon (negative = farebox surplus)"
                    >
                      {formatUsdM(alt.economics.npv_net_cost_m)} NPV
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
