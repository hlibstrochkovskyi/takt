import { Check, ChevronDown, ChevronRight, Play, RotateCcw, X } from "lucide-react";
import { useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import type { ObjectiveWeights, ParetoAlternativeDto, TransitMode } from "../ipc/types";
import { useAppStore } from "../store/appStore";
import { formatUsdM } from "../utils/format";
import {
  MODE_COLORS as MODE_DOT_COLORS,
  PrecisionSlider,
  SectionHeader,
  SegmentedControl,
  ToggleSwitch,
} from "./ui";

/** What a proposal achieves: simulated if possible, otherwise as estimated by the search. */
function outcomeOf(alternative: ParetoAlternativeDto, usualTimeMin: number) {
  const { simulated, fast_metrics: estimate } = alternative;
  return {
    transitShare: simulated?.transit_share_pct ?? estimate.transit_share_pct,
    timeChangeMin: simulated?.avg_time_change_min ?? estimate.avg_travel_time_min - usualTimeMin,
    economics: simulated?.economics ?? alternative.economics,
  };
}

function signed(value: number, digits: number): string {
  const text = Math.abs(value).toFixed(digits);
  if (Number(text) === 0) return text;
  return `${value < 0 ? "−" : "+"}${text}`;
}

function ParetoFrontChart({
  alternatives,
  usualTimeMin,
  appliedId,
  onSelect,
}: {
  alternatives: ParetoAlternativeDto[];
  usualTimeMin: number;
  appliedId: number | null;
  onSelect: (id: number) => void;
}) {
  const [xAxis, setXAxis] = useState<"capex" | "npv">("capex");
  if (alternatives.length === 0) return null;

  const w = 272;
  const h = 112;
  const padL = 36;
  const padR = 12;
  const padT = 14;
  const padB = 20;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;

  const shareOf = (a: ParetoAlternativeDto) => outcomeOf(a, usualTimeMin).transitShare;
  const xVal = (a: ParetoAlternativeDto) => {
    const { economics } = outcomeOf(a, usualTimeMin);
    return xAxis === "capex" ? Math.max(0, economics.capex_total_m) : economics.npv_net_cost_m;
  };
  const xs = alternatives.map(xVal);
  const shares = alternatives.map(shareOf);

  const minX = Math.min(...xs);
  const maxX = Math.max(minX + 20, ...xs);
  const minSh = Math.max(0, Math.min(...shares) - 2);
  const maxSh = Math.max(minSh + 5, Math.max(...shares) + 2);

  // With costs from a few buses to a metro, a logarithmic axis keeps the cheap ones apart.
  const useSymlog = maxX - minX > 300;
  const xMap = (v: number) =>
    useSymlog ? Math.sign(v) * Math.log1p(Math.abs(v) / 45) : v;
  const minXm = xMap(minX);
  const maxXm = Math.max(minXm + 1e-3, xMap(maxX));

  const xOf = (v: number) => padL + ((xMap(v) - minXm) / (maxXm - minXm)) * plotW;
  const yOf = (v: number) => padT + ((maxSh - v) / (maxSh - minSh)) * plotH;
  const showBreakeven = xAxis === "npv" && minX < 0 && maxX > 0;

  // Connect the proposals that no cheaper one beats in ridership.
  const sorted = [...alternatives].sort((a, b) => xVal(a) - xVal(b));
  const envelope: ParetoAlternativeDto[] = [];
  let bestShare = -Infinity;
  for (const a of sorted) {
    if (shareOf(a) > bestShare + 1e-6) {
      envelope.push(a);
      bestShare = shareOf(a);
    }
  }
  const polyPts =
    envelope.length >= 2
      ? envelope
          .map((a) => `${xOf(xVal(a)).toFixed(1)},${yOf(shareOf(a)).toFixed(1)}`)
          .join(" ")
      : "";

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between">
        <span className="text-[11px] text-[var(--takt-text-2)]">
          {xAxis === "capex" ? "CAPEX" : "Net NPV"} vs Transit Share
        </span>
        <div className="w-24">
          <SegmentedControl
            size="xs"
            ariaLabel="Pareto X axis"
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
        className="h-28 w-full select-none rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]"
      >
        <line
          x1={padL}
          y1={padT + plotH * 0.5}
          x2={w - padR}
          y2={padT + plotH * 0.5}
          stroke="rgba(255,255,255,0.06)"
          strokeDasharray="2 3"
        />
        <line
          x1={padL}
          y1={padT + plotH}
          x2={w - padR}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.14)"
        />
        <line
          x1={padL}
          y1={padT}
          x2={padL}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.14)"
        />
        {showBreakeven && (
          <line
            x1={xOf(0)}
            y1={padT}
            x2={xOf(0)}
            y2={padT + plotH}
            stroke="rgba(74,222,128,0.45)"
            strokeDasharray="2 2"
          />
        )}
        {polyPts && (
          <polyline
            fill="none"
            stroke="rgba(238,240,244,0.32)"
            strokeWidth={1.25}
            strokeDasharray="3 2"
            points={polyPts}
          />
        )}
        {alternatives.map((a) => {
          const cx = xOf(xVal(a));
          const cy = yOf(shareOf(a));
          const { economics, timeChangeMin } = outcomeOf(a, usualTimeMin);
          const isApplied = appliedId === a.id;
          return (
            <g
              key={a.id}
              role="button"
              tabIndex={0}
              aria-label={`Apply option #${a.id} ${a.label}`}
              onClick={() => onSelect(a.id)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(a.id);
                }
              }}
              className="cursor-pointer focus:outline-none"
            >
              <title>
                {`${a.label} · ${a.line_count}L · CAPEX ${formatUsdM(economics.capex_total_m, 0)} · Net ${formatUsdM(economics.npv_net_cost_m, 0)} · PT ${shareOf(a).toFixed(1)}% · ${signed(timeChangeMin, 2)} min per trip`}
              </title>
              <circle
                cx={cx}
                cy={cy}
                r={isApplied ? 5.5 : 4.2}
                fill={isApplied ? "#eef0f4" : "#808796"}
                stroke="#0b0c0e"
                strokeWidth={1.5}
              />
              <text
                x={cx}
                y={cy - 8}
                textAnchor="middle"
                fill={isApplied ? "#eef0f4" : "#a5abb8"}
                fontSize={9}
                fontFamily="var(--font-mono)"
              >
                #{a.id}
              </text>
            </g>
          );
        })}
        <text x={padL} y={h - 5} fill="#808796" fontSize={9} fontFamily="var(--font-mono)">
          {formatUsdM(minX, 0)}
        </text>
        <text
          x={w - padR}
          y={h - 5}
          textAnchor="end"
          fill="#808796"
          fontSize={9}
          fontFamily="var(--font-mono)"
        >
          {formatUsdM(maxX, 0)}
        </text>
        <text
          x={padL - 5}
          y={padT + 4}
          textAnchor="end"
          fill="#808796"
          fontSize={9}
          fontFamily="var(--font-mono)"
        >
          {maxSh.toFixed(0)}%
        </text>
        <text
          x={padL - 5}
          y={padT + plotH}
          textAnchor="end"
          fill="#808796"
          fontSize={9}
          fontFamily="var(--font-mono)"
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
    optVerify,
    optWeights,
    isOptimizing,
    isImportingOsm,
    isSimulating,
    optProgress,
    optResult,
    appliedParetoId,
    simResult,
    simStale,
    optStale,
    economicsSummary,
    economicsSummaryRunId,
    transitSnapshot,
    loadedPolicy,
    useRlPolicy,
    cordonEnabled,
    cordonRadiusM,
    cordonTollUsd,
    bikeAccessEnabled,
    parkAndRideEnabled,
    setOptimizerOpen,
    updateEconParams,
    toggleOptMode,
    setOptMaxNewLines,
    setOptIterations,
    setOptVerify,
    setOptWeight,
    setCordonEnabled,
    setCordonRadiusM,
    setCordonTollUsd,
    setTransitAccess,
    runLockAndOptimize,
    cancelCurrentOptimizer,
    applyParetoAlt,
    restorePreOptimizerNetwork,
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
      optVerify: s.optVerify,
      optWeights: s.optWeights,
      isOptimizing: s.isOptimizing,
      isImportingOsm: s.isImportingOsm,
      isSimulating: s.isSimulating,
      optProgress: s.optProgress,
      optResult: s.optResult,
      appliedParetoId: s.appliedParetoId,
      simResult: s.simResult,
      simStale: s.simStale,
      optStale: s.optStale,
      economicsSummary: s.economicsSummary,
      economicsSummaryRunId: s.economicsSummaryRunId,
      transitSnapshot: s.transitSnapshot,
      loadedPolicy: s.loadedPolicy,
      useRlPolicy: s.useRlPolicy,
      cordonEnabled: s.cordonEnabled,
      cordonRadiusM: s.cordonRadiusM,
      cordonTollUsd: s.cordonTollUsd,
      bikeAccessEnabled: s.bikeAccessEnabled,
      parkAndRideEnabled: s.parkAndRideEnabled,
      setOptimizerOpen: s.setOptimizerOpen,
      updateEconParams: s.updateEconParams,
      toggleOptMode: s.toggleOptMode,
      setOptMaxNewLines: s.setOptMaxNewLines,
      setOptIterations: s.setOptIterations,
      setOptVerify: s.setOptVerify,
      setOptWeight: s.setOptWeight,
      setCordonEnabled: s.setCordonEnabled,
      setCordonRadiusM: s.setCordonRadiusM,
      setCordonTollUsd: s.setCordonTollUsd,
      setTransitAccess: s.setTransitAccess,
      runLockAndOptimize: s.runLockAndOptimize,
      cancelCurrentOptimizer: s.cancelCurrentOptimizer,
      applyParetoAlt: s.applyParetoAlt,
      restorePreOptimizerNetwork: s.restorePreOptimizerNetwork,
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
    <div
      className={
        embedded
          ? "flex flex-col gap-3"
          : "takt-panel pointer-events-auto flex max-h-full w-[296px] flex-col gap-3 overflow-y-auto rounded-[8px] p-3"
      }
    >
      {!embedded && (
        <div className="flex items-center justify-between border-b border-white/[0.07] pb-2">
          <span className="text-[12px] font-semibold text-[var(--takt-text)]">Optimizer</span>
          <button
            type="button"
            aria-label="Close optimizer"
            onClick={() => setOptimizerOpen(false)}
            className="takt-btn-ghost rounded p-0.5"
          >
            <X className="h-3.5 w-3.5" strokeWidth={1.6} />
          </button>
        </div>
      )}

      {/* Budget & Fare Controls */}
      <div className="space-y-2.5">
        <SectionHeader
          title="Budget"
          right={
            lockedCount > 0 ? (
              <span className="font-mono text-[10px] text-[var(--takt-text-2)] tabular-nums">
                {lockedCount} locked
              </span>
            ) : null
          }
        />

        <SegmentedControl
          size="xs"
          ariaLabel="Budget mode"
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
              valueDisplay={formatUsdM(econParams.max_capex_m, 0)}
              value={econParams.max_capex_m}
              min={40}
              max={8000}
              step={40}
              editUnit="M"
              onChange={(v) => updateEconParams({ max_capex_m: v })}
            />
            <PrecisionSlider
              compact
              label="Net Annual OPEX"
              valueDisplay={`$${econParams.max_annual_opex_m.toFixed(0)}M/yr`}
              value={econParams.max_annual_opex_m}
              min={5}
              max={500}
              step={5}
              editUnit="M"
              onChange={(v) => updateEconParams({ max_annual_opex_m: v })}
            />
          </div>
        )}

        <div className="grid grid-cols-2 items-end gap-3">
          <PrecisionSlider
            compact
            label="Fare per trip"
            valueDisplay={`$${econParams.fare_per_boarding_usd.toFixed(2)}`}
            value={econParams.fare_per_boarding_usd}
            min={0}
            max={5}
            step={0.25}
            editUnit="$"
            onChange={(v) =>
              updateEconParams({
                fare_per_boarding_usd: v,
                include_farebox_revenue: v > 0,
              })
            }
          />
          <div className="space-y-1">
            <span className="block text-[11px] text-[var(--takt-text-2)]">Horizon</span>
            <SegmentedControl
              size="xs"
              ariaLabel="Analysis horizon years"
              value={String(econParams.horizon_years)}
              onChange={(v) => updateEconParams({ horizon_years: Number(v) })}
              options={[
                { value: "20", label: "20y" },
                { value: "25", label: "25y" },
                { value: "30", label: "30y" },
              ]}
            />
          </div>
        </div>
      </div>

      {/* Congestion Pricing Cordon */}
      <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
        <div className="flex items-center justify-between">
          <SectionHeader title="Cordon Pricing" />
          <ToggleSwitch
            ariaLabel="Enable cordon pricing"
            checked={cordonEnabled}
            onChange={setCordonEnabled}
          />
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
              editUnit="$"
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
              editUnit="m"
              onChange={setCordonRadiusM}
            />
          </div>
        )}
      </div>

      {/* Modes & Search */}
      <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
        <SectionHeader title="Modes & Search" />
        <div className="grid grid-cols-4 gap-1">
          {(["Bus", "Brt", "Tram", "Metro"] as TransitMode[]).map((m) => {
            const on = optAllowedModes.includes(m);
            return (
              <button
                key={m}
                type="button"
                aria-pressed={on}
                onClick={() => toggleOptMode(m)}
                className={`flex items-center justify-center gap-1.5 rounded-[5px] border py-1 text-[10.5px] font-medium transition-colors ${
                  on
                    ? "border-white/[0.18] bg-[var(--takt-active)] text-[var(--takt-text)]"
                    : "border-white/[0.07] bg-transparent text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
                }`}
              >
                <span
                  className="h-1.5 w-1.5 rounded-full transition-opacity"
                  style={{
                    backgroundColor: MODE_DOT_COLORS[m],
                    opacity: on ? 1 : 0.3,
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
            max={60}
            step={1}
            onChange={setOptMaxNewLines}
          />
          <PrecisionSlider
            compact
            label="Iterations"
            valueDisplay={optIterations}
            value={optIterations}
            min={16}
            max={200}
            step={8}
            onChange={setOptIterations}
          />
        </div>
        <div className="flex items-center justify-between gap-2 pt-0.5">
          <ToggleSwitch
            label="Bike+Ride"
            checked={bikeAccessEnabled}
            disabled={isOptimizing || isSimulating || isImportingOsm}
            onChange={(v) => void setTransitAccess({ bike: v })}
          />
          <ToggleSwitch
            label="Park & Ride"
            checked={parkAndRideEnabled}
            disabled={isOptimizing || isSimulating || isImportingOsm}
            onChange={(v) => void setTransitAccess({ pnr: v })}
          />
        </div>
      </div>

      <div
        className="border-t border-white/[0.07] pt-2"
        title="Simulates a full day with every proposal, so that the results do not rest on the estimates of the search. Takes about as long as a few 24h runs."
      >
        <ToggleSwitch
          label="Simulate proposals (24h)"
          checked={optVerify}
          disabled={isOptimizing}
          onChange={setOptVerify}
        />
      </div>

      {/* Collapsible Objective Weights */}
      <div className="border-t border-white/[0.07] pt-2">
        <button
          type="button"
          aria-expanded={weightsOpen}
          onClick={() => setWeightsOpen(!weightsOpen)}
          className="flex w-full items-center justify-between text-[11px] text-[var(--takt-text-2)] hover:text-[var(--takt-text)] transition-colors"
        >
          <span className="flex items-center gap-1 font-medium">
            {weightsOpen ? (
              <ChevronDown className="h-3.5 w-3.5" strokeWidth={1.6} />
            ) : (
              <ChevronRight className="h-3.5 w-3.5" strokeWidth={1.6} />
            )}
            Objective Weights
          </span>
          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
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
      <div className="flex items-center justify-between gap-2 border-t border-white/[0.07] pt-2 text-[11px]">
        <span className="text-[var(--takt-text-2)] shrink-0">Policy</span>
        {loadedPolicy ? (
          <div className="flex min-w-0 items-center gap-1.5">
            <ToggleSwitch
              ariaLabel="Use loaded ONNX policy"
              checked={useRlPolicy}
              disabled={isOptimizing}
              onChange={setUseRlPolicy}
            />
            <span className="truncate font-mono text-[10.5px] text-[var(--takt-text)]">
              {loadedPolicy.name}
            </span>
            <button
              type="button"
              aria-label="Unload policy"
              disabled={isOptimizing}
              onClick={() => void unloadPolicy()}
              className="takt-btn-ghost rounded p-0.5 disabled:opacity-40"
              title="Unload policy"
            >
              <X className="h-3 w-3" strokeWidth={1.6} />
            </button>
          </div>
        ) : (
          <div className="flex items-center gap-2">
            <span className="text-[11px] text-[var(--takt-text-3)]">Heuristic</span>
            <button
              type="button"
              disabled={isOptimizing}
              onClick={() => void loadPolicyFromDisk()}
              className="takt-btn-secondary rounded-[5px] px-2 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
            >
              Load .onnx
            </button>
          </div>
        )}
      </div>

      {/* Primary Action */}
      <button
        type="button"
        disabled={isOptimizing || isSimulating || isImportingOsm}
        onClick={() => void runLockAndOptimize()}
        className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-semibold disabled:opacity-35"
      >
        {lockedCount > 0 ? `Optimize (${lockedCount} locked)` : "Optimize Network"}
      </button>

      {!optVerify && (!simResult || simStale) && !isOptimizing && !isSimulating && (
        <div className="flex items-center justify-between gap-2 rounded-[6px] border border-amber-400/20 bg-amber-500/[0.06] px-2.5 py-1.5">
          <span className="text-[10.5px] leading-snug text-amber-200/85">
            {simResult
              ? "24h traffic is outdated. Re-run 24h baseline so speeds & depots match congestion."
              : "No 24h baseline yet — optimizer will use assumed traffic."}
          </span>
          <button
            type="button"
            disabled={isImportingOsm}
            onClick={() => void run24hSimulation()}
            className="shrink-0 rounded-[5px] border border-amber-300/30 bg-amber-400/15 px-2 py-1 text-[10.5px] font-medium text-amber-100 hover:bg-amber-400/25 transition-colors disabled:opacity-40"
          >
            Run 24h
          </button>
        </div>
      )}

      {isOptimizing && optProgress && (
        <div className="space-y-1.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2">
          <div className="flex items-center justify-between text-[11px] tabular-nums">
            <span className="text-[var(--takt-text)] font-medium">
              {optProgress.evaluated_candidates} evaluated
            </span>
            <button
              type="button"
              onClick={() => void cancelCurrentOptimizer()}
              className="text-rose-300 hover:text-rose-200 font-medium"
            >
              Cancel
            </button>
          </div>
          <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.1]">
            <div
              className="h-full bg-[var(--takt-chalk)] transition-all duration-150"
              style={{ width: `${Math.round(optProgress.fraction * 100)}%` }}
            />
          </div>
          <p className="truncate text-[10.5px] text-[var(--takt-text-3)]">{optProgress.message}</p>
        </div>
      )}

      {/* Zero-results diagnostic state */}
      {optResult && optResult.alternatives.length === 0 && (
        <div className="rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2.5 text-[11px] text-[var(--takt-text-2)]">
          No feasible transit alternatives met the current budget or mode constraints (
          <span className="font-mono tabular-nums">{optResult.evaluated_candidates}</span> tested).
          Try raising the CAPEX ceiling or enabling Bus/BRT.
        </div>
      )}

      {/* Pareto Front Results */}
      {optResult && optResult.alternatives.length > 0 && (
        <div className="space-y-2.5 border-t border-white/[0.07] pt-2.5">
          <div className="flex items-center justify-between gap-2 text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
            <span className="truncate font-mono">
              {optResult.evaluated_candidates} tested · {optResult.feasible_candidates} shortlisted
              {optResult.policy_name ? ` · ${optResult.policy_name}` : ""}
            </span>
            <span className="shrink-0 font-mono text-[var(--takt-text)]">
              {(optResult.duration_ms / 1000).toFixed(2)}s
            </span>
          </div>

          {optStale && (
            <div className="rounded-[6px] border border-amber-400/25 bg-amber-500/[0.08] px-2.5 py-1.5 text-[10.5px] leading-snug text-amber-200/90">
              Constraints or population changed — re-run Optimize before applying alternatives.
            </div>
          )}

          <div className="text-[10.5px] text-[var(--takt-text-2)]">
            {optResult.alternatives.every((alt) => alt.simulated)
              ? "Results of a simulated day, compared with the day without transit."
              : optResult.used_simulated_roads
                ? "Estimates with road times of the last matching 24h run."
                : "Estimates with assumed traffic. Simulate the proposals to check them."}
          </div>
          <ParetoFrontChart
            alternatives={optResult.alternatives}
            usualTimeMin={optResult.baseline_avg_time_min}
            appliedId={appliedParetoId}
            onSelect={(id) => {
              if (!optStale) void applyParetoAlt(id);
            }}
          />

          {appliedParetoId !== null && (
            <button
              type="button"
              onClick={() => void restorePreOptimizerNetwork()}
              className="takt-btn-secondary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1 text-[11px] font-medium"
            >
              <RotateCcw className="h-3 w-3" strokeWidth={1.6} />
              Restore Pre-Optimizer Network
            </button>
          )}

          <div className="divide-y divide-white/[0.06] rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
            {optResult.alternatives.map((alt) => {
              const isApplied = appliedParetoId === alt.id;
              const { transitShare, timeChangeMin, economics } = outcomeOf(
                alt,
                optResult.baseline_avg_time_min,
              );
              const estimate = alt.fast_metrics;
              const estimatedChange =
                estimate.avg_travel_time_min - optResult.baseline_avg_time_min;
              const co2SavedKt = economics.annual_co2_saved_tons / 1000;
              const co2Neutral = Math.abs(co2SavedKt) < 0.05;
              const co2Text = co2Neutral
                ? "0.0kt CO₂"
                : co2SavedKt > 0
                  ? `-${co2SavedKt.toFixed(1)}kt CO₂`
                  : `+${Math.abs(co2SavedKt).toFixed(1)}kt CO₂`;

              return (
                <div
                  key={alt.id}
                  className={`px-2.5 py-2 transition-colors ${
                    isApplied ? "bg-white/[0.08]" : "hover:bg-white/[0.035]"
                  }`}
                >
                  <div className="flex items-center justify-between gap-1.5">
                    <div className="flex min-w-0 items-center gap-1.5">
                      <span className="font-mono text-[10px] text-[var(--takt-text-3)]">
                        #{alt.id}
                      </span>
                      <span className="truncate text-[11.5px] font-medium text-[var(--takt-text)]">
                        {alt.label}
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {(() => {
                        const has24h = isApplied && simResult && !simStale && !isSimulating;
                        const err24h = has24h ? simResult.verified_validation.error_count : 0;
                        const warn24h = has24h
                          ? simResult.verified_validation.warning_count
                          : alt.validation.warning_count;
                        const shortfall24h = has24h ? simResult.depot_shortfall : 0;
                        const hasVerifiedEcon =
                          has24h &&
                          economicsSummary !== null &&
                          economicsSummaryRunId === simResult.run_id;
                        const verifiedWithinBudget = has24h
                          ? hasVerifiedEcon && economicsSummary.within_budget
                          : alt.within_budget && economics.within_budget;
                        const overBudget24h =
                          has24h && hasVerifiedEcon && !economicsSummary.within_budget;
                        const allClean =
                          alt.is_feasible &&
                          verifiedWithinBudget &&
                          err24h === 0 &&
                          shortfall24h === 0 &&
                          warn24h === 0;
                        return (
                          <>
                            {allClean && (
                              <Check
                                className="h-3 w-3 text-emerald-400"
                                strokeWidth={2}
                                aria-label="Within budget, no validation issues"
                              />
                            )}
                            {overBudget24h && (
                              <span
                                className="text-[10px] font-medium text-amber-300"
                                title="24h verified fleet/revenue exceeds active budget ceiling"
                              >
                                24h: over budget
                              </span>
                            )}
                            {err24h > 0 && (
                              <span
                                className="text-[10px] font-medium text-rose-400"
                                title={simResult?.verified_validation.issues
                                  .map((issue) => issue.message)
                                  .join("\n")}
                              >
                                24h: {err24h} err
                              </span>
                            )}
                            {err24h === 0 && warn24h > 0 && (
                              <span
                                className="text-[10px] text-amber-300"
                                title={(has24h
                                  ? simResult.verified_validation.issues
                                  : alt.validation.issues
                                )
                                  .map((issue) => issue.message)
                                  .join("\n")}
                              >
                                {warn24h} warn
                              </span>
                            )}
                          </>
                        );
                      })()}
                      {isApplied ? (
                        <button
                          type="button"
                          disabled={isSimulating}
                          onClick={() => void run24hSimulation()}
                          className="takt-btn-primary flex items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-semibold disabled:opacity-40"
                          title="Simulate a day with this network and show its traffic on the map"
                        >
                          <Play className="h-2.5 w-2.5" strokeWidth={2} />
                          Run 24h
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={optStale || isOptimizing}
                          onClick={() => void applyParetoAlt(alt.id)}
                          title={optStale ? "Re-run Optimize to match current constraints" : undefined}
                          className="takt-btn-secondary rounded-[4px] px-2 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
                        >
                          Apply
                        </button>
                      )}
                    </div>
                  </div>

                  <div
                    className="mt-1.5 grid grid-cols-[auto_auto_1fr] gap-x-2.5 gap-y-0.5 font-mono text-[10.5px] tabular-nums"
                    title={
                      alt.simulated
                        ? `Estimated by the search: PT ${estimate.transit_share_pct.toFixed(1)}%, ${signed(estimatedChange, 2)} min per trip`
                        : "Estimated by the search"
                    }
                  >
                    <span className="whitespace-nowrap text-[var(--takt-text)]">
                      PT {transitShare.toFixed(1)}%
                    </span>
                    <span className="whitespace-nowrap text-[var(--takt-text-2)]">
                      {signed(timeChangeMin, 2)} min/trip
                    </span>
                    <span className="whitespace-nowrap text-right text-[var(--takt-text)]">
                      {formatUsdM(economics.capex_total_m, 0)} CAP
                    </span>
                    <span className="whitespace-nowrap text-[var(--takt-text-3)]">
                      {alt.line_count}L / {alt.depot_count}D
                    </span>
                    <span
                      className={`whitespace-nowrap ${
                        co2Neutral
                          ? "text-[var(--takt-text-3)]"
                          : co2SavedKt > 0
                            ? "text-emerald-400"
                            : "text-rose-400"
                      }`}
                    >
                      {co2Text}
                    </span>
                    <span
                      className={`whitespace-nowrap text-right ${
                        economics.npv_net_cost_m <= 0
                          ? "text-emerald-400"
                          : "text-[var(--takt-text-2)]"
                      }`}
                    >
                      {formatUsdM(economics.npv_net_cost_m, 0)} NPV
                    </span>
                  </div>
                  {isApplied && simResult && !simStale && !isSimulating && (
                    <div className="mt-1.5 border-t border-white/10 pt-1.5 text-[10.5px] tabular-nums text-[var(--takt-text-2)]">
                      24h · PT {simResult.metrics.transit_share_pct.toFixed(1)}% · {simResult.metrics.avg_travel_time_min.toFixed(1)} min completed
                      {simResult.depot_shortfall > 0 && <div className="text-amber-300">Depot shortfall · {simResult.depot_shortfall} vehicles</div>}
                      <div>Unfinished {(simResult.metrics.active_at_midnight + simResult.metrics.deferred_trips).toLocaleString()} · Unreachable {simResult.metrics.unreachable_trips.toLocaleString()}</div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
