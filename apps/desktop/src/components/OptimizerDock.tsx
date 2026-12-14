import { Check, ChevronDown, ChevronRight, Play, X } from "lucide-react";
import { useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import type { ObjectiveWeights, ParetoAlternativeDto, TransitMode } from "../ipc/types";
import { useAppStore } from "../store/appStore";
import {
  formatUsdM,
  MODE_DOT_COLORS,
  PrecisionSlider,
  SectionHeader,
  SegmentedControl,
  ToggleSwitch,
} from "./ui";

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

  const w = 286;
  const h = 112;
  const padL = 34;
  const padR = 12;
  const padT = 14;
  const padB = 20;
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
    <div className="space-y-1.5">
      <div className="flex items-center justify-between">
        <span className="text-[10px] text-[#7a808d]">
          Pareto · {xAxis === "capex" ? "CAPEX" : "Net NPV"} vs PT %
        </span>
        <div className="w-24">
          <SegmentedControl
            size="xs"
            value={xAxis}
            onChange={setXAxis}
            options={[
              { value: "capex", label: "CAPEX" },
              { value: "npv", label: "NPV" },
            ]}
          />
        </div>
      </div>

      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="h-28 w-full select-none rounded-[6px] border border-white/[0.06] bg-black/30"
      >
        {/* Subtle grid */}
        <line
          x1={padL}
          y1={padT + plotH * 0.5}
          x2={w - padR}
          y2={padT + plotH * 0.5}
          stroke="rgba(255,255,255,0.05)"
          strokeDasharray="2 3"
        />
        <line
          x1={padL}
          y1={padT + plotH}
          x2={w - padR}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.12)"
        />
        <line
          x1={padL}
          y1={padT}
          x2={padL}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.12)"
        />
        {showBreakeven && (
          <line
            x1={xOf(0)}
            y1={padT}
            x2={xOf(0)}
            y2={padT + plotH}
            stroke="rgba(74,222,128,0.4)"
            strokeDasharray="2 2"
          />
        )}
        <polyline
          fill="none"
          stroke="rgba(236,238,242,0.35)"
          strokeWidth={1.3}
          strokeDasharray="3 2"
          points={polyPts}
        />
        {alternatives.map((a) => {
          const cx = xOf(xVal(a));
          const cy = yOf(a.fast_metrics.transit_share_pct);
          const isApplied = appliedId === a.id;
          return (
            <g key={a.id} onClick={() => onSelect(a.id)} className="cursor-pointer">
              <title>
                {`${a.label} · ${a.line_count}L · CAPEX ${formatUsdM(a.economics.capex_total_m, 0)} · Net ${formatUsdM(a.economics.npv_net_cost_m, 0)} · PT ${a.fast_metrics.transit_share_pct.toFixed(1)}% · Avg ${a.fast_metrics.avg_travel_time_min.toFixed(1)}m`}
              </title>
              <circle
                cx={cx}
                cy={cy}
                r={isApplied ? 5.5 : 4}
                fill={isApplied ? "#eceef2" : "#7a808d"}
                stroke="#0b0c0e"
                strokeWidth={1.5}
              />
              <text
                x={cx}
                y={cy - 8}
                textAnchor="middle"
                fill={isApplied ? "#eceef2" : "#9499a6"}
                fontSize={8.5}
                fontFamily="monospace"
              >
                #{a.id}
              </text>
            </g>
          );
        })}
        <text x={padL} y={h - 5} fill="#5e636e" fontSize={8.5} fontFamily="monospace">
          {formatUsdM(minX, 0)}
        </text>
        <text
          x={w - padR}
          y={h - 5}
          textAnchor="end"
          fill="#5e636e"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {formatUsdM(maxX, 0)}
        </text>
        <text
          x={padL - 5}
          y={padT + 4}
          textAnchor="end"
          fill="#5e636e"
          fontSize={8.5}
          fontFamily="monospace"
        >
          {maxSh.toFixed(0)}%
        </text>
        <text
          x={padL - 5}
          y={padT + plotH}
          textAnchor="end"
          fill="#5e636e"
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
  const [weightsOpen, setWeightsOpen] = useState(false);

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

  const lockedCount = transitSnapshot?.lines.filter((l) => l.locked).length ?? 0;

  return (
    <div className={embedded ? "flex flex-col gap-3" : "takt-panel pointer-events-auto flex max-h-full w-[312px] flex-col gap-3 overflow-y-auto rounded-[8px] p-3"}>
      {!embedded && (
        <div className="flex items-center justify-between border-b border-white/[0.06] pb-2">
          <span className="text-[12px] font-medium text-[#eceef2]">Optimizer</span>
          <button
            type="button"
            onClick={() => setOptimizerOpen(false)}
            className="takt-btn-ghost rounded p-0.5"
          >
            <X className="h-3.5 w-3.5" strokeWidth={1.5} />
          </button>
        </div>
      )}

      {/* Fiscal & Fare Controls */}
      <div className="space-y-2.5">
        <SectionHeader
          title="Budget"
          right={
            lockedCount > 0 ? (
              <span className="font-mono text-[10px] text-[#9499a6] tabular-nums">
                {lockedCount} locked
              </span>
            ) : null
          }
        />

        <SegmentedControl
          size="xs"
          value={econParams.realistic_budget ? "budgeted" : "sandbox"}
          onChange={(v) => updateEconParams({ realistic_budget: v === "budgeted" })}
          options={[
            { value: "sandbox", label: "Unconstrained" },
            { value: "budgeted", label: "Capped" },
          ]}
        />

        {econParams.realistic_budget && (
          <div className="space-y-2 pt-0.5">
            <PrecisionSlider
              compact
              label="CAPEX Ceiling"
              valueDisplay={`$${econParams.max_capex_m.toFixed(0)}M`}
              value={econParams.max_capex_m}
              min={40}
              max={3000}
              step={20}
              onChange={(v) => updateEconParams({ max_capex_m: v })}
            />
            <PrecisionSlider
              compact
              label="Net Annual OPEX"
              valueDisplay={`$${econParams.max_annual_opex_m.toFixed(0)}M/yr`}
              value={econParams.max_annual_opex_m}
              min={5}
              max={250}
              step={5}
              onChange={(v) => updateEconParams({ max_annual_opex_m: v })}
            />
          </div>
        )}

        <div className="grid grid-cols-2 gap-3">
          <PrecisionSlider
            compact
            label="Fare"
            valueDisplay={`$${econParams.fare_per_boarding_usd.toFixed(2)}`}
            value={econParams.fare_per_boarding_usd}
            min={0}
            max={5}
            step={0.25}
            onChange={(v) =>
              updateEconParams({
                fare_per_boarding_usd: v,
                include_farebox_revenue: v > 0,
              })
            }
          />
          <PrecisionSlider
            compact
            label="Horizon"
            valueDisplay={`${econParams.horizon_years}y`}
            value={econParams.horizon_years}
            min={20}
            max={30}
            step={5}
            onChange={(v) => updateEconParams({ horizon_years: v })}
          />
        </div>
      </div>

      {/* Congestion Pricing Cordon */}
      <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-1.5">
            {cordonEnabled && <span className="h-1.5 w-1.5 rounded-full bg-rose-400" />}
            <span className="text-[11px] font-medium text-[#8b909a]">Cordon Pricing</span>
          </div>
          <ToggleSwitch checked={cordonEnabled} onChange={setCordonEnabled} />
        </div>
        {cordonEnabled && (
          <div className="grid grid-cols-2 gap-3 pt-0.5">
            <PrecisionSlider
              compact
              label="Toll"
              valueDisplay={`$${cordonTollUsd.toFixed(0)}`}
              value={cordonTollUsd}
              min={2}
              max={25}
              step={1}
              onChange={setCordonTollUsd}
            />
            <PrecisionSlider
              compact
              label="Radius"
              valueDisplay={`${(cordonRadiusM / 1000).toFixed(1)} km`}
              value={cordonRadiusM}
              min={400}
              max={3500}
              step={100}
              onChange={setCordonRadiusM}
            />
          </div>
        )}
      </div>

      {/* Modes & Search */}
      <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
        <SectionHeader title="Modes & Search" />
        <div className="grid grid-cols-4 gap-1">
          {(["Bus", "Brt", "Tram", "Metro"] as TransitMode[]).map((m) => {
            const on = optAllowedModes.includes(m);
            return (
              <button
                key={m}
                type="button"
                onClick={() => toggleOptMode(m)}
                className={`flex items-center justify-center gap-1.5 rounded-[5px] border py-1 text-[10px] font-medium transition-colors ${
                  on
                    ? "border-white/[0.16] bg-[#252830] text-[#eceef2]"
                    : "border-white/[0.06] bg-transparent text-[#5e636e] hover:text-[#9499a6]"
                }`}
              >
                <span
                  className="h-1.5 w-1.5 rounded-full transition-opacity"
                  style={{
                    backgroundColor: MODE_DOT_COLORS[m],
                    opacity: on ? 1 : 0.25,
                  }}
                />
                {m === "Brt" ? "BRT" : m}
              </button>
            );
          })}
        </div>
        <div className="grid grid-cols-2 gap-3">
          <PrecisionSlider
            compact
            label="Max Lines"
            valueDisplay={optMaxNewLines}
            value={optMaxNewLines}
            min={2}
            max={10}
            step={1}
            onChange={setOptMaxNewLines}
          />
          <PrecisionSlider
            compact
            label="Iterations"
            valueDisplay={optIterations}
            value={optIterations}
            min={16}
            max={80}
            step={8}
            onChange={setOptIterations}
          />
        </div>
      </div>

      {/* Collapsible Objective Weights */}
      <div className="border-t border-white/[0.06] pt-2">
        <button
          type="button"
          onClick={() => setWeightsOpen(!weightsOpen)}
          className="flex w-full items-center justify-between text-[11px] text-[#8b909a] hover:text-[#eceef2] transition-colors"
        >
          <span className="flex items-center gap-1 font-medium">
            {weightsOpen ? (
              <ChevronDown className="h-3 w-3" strokeWidth={1.5} />
            ) : (
              <ChevronRight className="h-3 w-3" strokeWidth={1.5} />
            )}
            Objective Weights
          </span>
          <span className="font-mono text-[10px] text-[#5e636e] tabular-nums">
            {Math.round(optWeights.travel_time * 100)}/{Math.round(optWeights.transit_share * 100)}/
            {Math.round(optWeights.npv_cost * 100)}
          </span>
        </button>

        {weightsOpen && (
          <div className="mt-2 space-y-1.5">
            {(
              [
                ["travel_time", "Travel Time"],
                ["transit_share", "Transit Share"],
                ["npv_cost", "Low NPV Cost"],
                ["equity_p90", "Equity (P90)"],
                ["co2_reduction", "CO₂ Reduction"],
              ] as [keyof ObjectiveWeights, string][]
            ).map(([k, label]) => (
              <PrecisionSlider
                key={k}
                compact
                label={label}
                valueDisplay={Math.round(optWeights[k] * 100)}
                value={optWeights[k]}
                min={0}
                max={1}
                step={0.05}
                onChange={(v) => setOptWeight(k, v)}
              />
            ))}
          </div>
        )}
      </div>

      {/* Compact 1-Row Neural Policy Slot */}
      <div className="flex items-center justify-between gap-2 border-t border-white/[0.06] pt-2 text-[11px]">
        <span className="text-[#8b909a] shrink-0">Policy</span>
        {loadedPolicy ? (
          <div className="flex min-w-0 items-center gap-1.5">
            <ToggleSwitch
              checked={useRlPolicy}
              disabled={isOptimizing}
              onChange={setUseRlPolicy}
            />
            <span className="truncate font-mono text-[10px] text-[#c7cbd4]">
              {loadedPolicy.name}
            </span>
            <button
              type="button"
              disabled={isOptimizing}
              onClick={() => void unloadPolicy()}
              className="takt-btn-ghost rounded p-0.5 disabled:opacity-40"
              title="Unload policy"
            >
              <X className="h-3 w-3" strokeWidth={1.5} />
            </button>
          </div>
        ) : (
          <div className="flex items-center gap-2">
            <span className="font-mono text-[10px] text-[#5e636e]">Heuristic</span>
            <button
              type="button"
              disabled={isOptimizing}
              onClick={() => void loadPolicyFromDisk()}
              className="takt-btn-secondary rounded-[5px] px-2 py-0.5 text-[10px] font-medium disabled:opacity-40"
            >
              Load .onnx
            </button>
          </div>
        )}
      </div>

      {/* Primary Action */}
      <button
        type="button"
        disabled={isOptimizing || isSimulating}
        onClick={() => void runLockAndOptimize()}
        className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-medium disabled:opacity-35"
      >
        {lockedCount > 0 ? `Optimize (${lockedCount} locked)` : "Optimize Network"}
      </button>

      {isOptimizing && optProgress && (
        <div className="space-y-1.5 rounded-[6px] border border-white/[0.07] bg-black/35 p-2">
          <div className="flex items-center justify-between text-[10px] tabular-nums">
            <span className="text-[#eceef2] font-medium">
              {optProgress.evaluated_candidates} evaluated
            </span>
            <button
              type="button"
              onClick={() => void cancelCurrentOptimizer()}
              className="text-rose-400 hover:text-rose-300 font-medium"
            >
              Cancel
            </button>
          </div>
          <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.08]">
            <div
              className="h-full bg-[#eceef2] transition-all duration-150"
              style={{ width: `${Math.round(optProgress.fraction * 100)}%` }}
            />
          </div>
          <p className="truncate text-[10px] text-[#7a808d]">{optProgress.message}</p>
        </div>
      )}

      {/* Pareto Front Results */}
      {optResult && optResult.alternatives.length > 0 && (
        <div className="space-y-2.5 border-t border-white/[0.06] pt-2.5">
          <div className="flex items-center justify-between font-mono text-[10px] text-[#7a808d] tabular-nums">
            <span className="truncate">
              {optResult.evaluated_candidates} tested · {optResult.feasible_candidates} valid
              {optResult.policy_name ? ` · ${optResult.policy_name}` : ""}
            </span>
            <span className="shrink-0 text-[#c7cbd4]">
              {(optResult.duration_ms / 1000).toFixed(2)}s
            </span>
          </div>

          <ParetoFrontChart
            alternatives={optResult.alternatives}
            appliedId={appliedParetoId}
            onSelect={(id) => void applyParetoAlt(id)}
          />

          <div className="divide-y divide-white/[0.05] rounded-[6px] border border-white/[0.07] bg-black/25">
            {optResult.alternatives.map((alt) => {
              const isApplied = appliedParetoId === alt.id;
              const co2SavedKt = alt.economics.annual_co2_saved_tons / 1000;
              const co2Neutral = Math.abs(co2SavedKt) < 0.05;
              const co2Text = co2Neutral
                ? "0.0kt CO₂"
                : co2SavedKt > 0
                  ? `-${co2SavedKt.toFixed(1)}kt CO₂`
                  : `+${Math.abs(co2SavedKt).toFixed(1)}kt CO₂`;

              return (
                <div
                  key={alt.id}
                  onClick={() => void applyParetoAlt(alt.id)}
                  className={`cursor-pointer px-2.5 py-2 transition-colors ${
                    isApplied ? "bg-white/[0.07]" : "hover:bg-white/[0.035]"
                  }`}
                >
                  <div className="flex items-center justify-between gap-1.5">
                    <div className="flex min-w-0 items-center gap-1.5">
                      <span className="font-mono text-[10px] text-[#6d7380]">#{alt.id}</span>
                      <span className="truncate text-[11px] font-medium text-[#eceef2]">
                        {alt.label}
                      </span>
                    </div>
                    <div className="flex items-center gap-1 shrink-0">
                      {alt.is_feasible && alt.within_budget && (
                        <Check className="h-3 w-3 text-emerald-400/80" strokeWidth={2} />
                      )}
                      {isApplied ? (
                        <button
                          type="button"
                          disabled={isSimulating}
                          onClick={(e) => {
                            e.stopPropagation();
                            void run24hSimulation();
                          }}
                          className="takt-btn-primary flex items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[10px] font-medium disabled:opacity-40"
                          title="Verify with full 24h Meso simulation"
                        >
                          <Play className="h-2.5 w-2.5" strokeWidth={2} />
                          Verify 24h
                        </button>
                      ) : (
                        <span className="text-[10px] text-[#6d7380]">Show</span>
                      )}
                    </div>
                  </div>

                  <div className="mt-1 grid grid-cols-3 gap-x-2 gap-y-0.5 font-mono text-[10px] tabular-nums">
                    <span className="text-[#eceef2]">
                      PT {alt.fast_metrics.transit_share_pct.toFixed(1)}%
                    </span>
                    <span className="text-[#9499a6]">
                      {alt.fast_metrics.avg_travel_time_min.toFixed(1)} min
                    </span>
                    <span className="text-right text-[#c7cbd4]">
                      {formatUsdM(alt.economics.capex_total_m, 0)} CAP
                    </span>
                    <span className="text-[#6d7380]">
                      {alt.line_count}L / {alt.depot_count}D
                    </span>
                    <span
                      className={
                        co2Neutral
                          ? "text-[#6d7380]"
                          : co2SavedKt > 0
                            ? "text-emerald-400/90"
                            : "text-rose-400/90"
                      }
                    >
                      {co2Text}
                    </span>
                    <span
                      className={`text-right ${
                        alt.economics.npv_net_cost_m <= 0
                          ? "text-emerald-400/90"
                          : "text-[#9499a6]"
                      }`}
                    >
                      {formatUsdM(alt.economics.npv_net_cost_m, 0)} NPV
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
