import { Check, Play, RotateCcw } from "lucide-react";
import type {
  EconomicsSummary,
  OptimizationPayloadDto,
  ParetoAlternativeDto,
  SimulationPayload,
  ValidationReport,
} from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { formatUsdM } from "../../utils/format";
import { estimateOf, outcomeOf, signed } from "./outcome";
import { ParetoChart } from "./ParetoChart";

const OUTDATED = "The proposals no longer match the settings or the network.";

export function Proposals({ result }: { result: OptimizationPayloadDto }) {
  const s = useStoreFields(
    "optStale",
    "isOptimizing",
    "appliedParetoId",
    "applyParetoAlt",
    "restorePreOptimizerNetwork",
  );
  const { alternatives, baseline_avg_time_min: usualTimeMin } = result;
  if (alternatives.length === 0) {
    return (
      <div className="rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2.5 text-[11px] text-[var(--takt-text-2)]">
        None of the {result.evaluated_candidates} tested networks fits the budget and the allowed
        modes. Try raising the CAPEX ceiling or enabling Bus/BRT.
      </div>
    );
  }

  const isBlocked = s.optStale || s.isOptimizing;
  return (
    <div className="space-y-2.5 border-t border-white/[0.07] pt-2.5">
      <div className="flex items-center justify-between gap-2 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
        <span className="truncate">
          {result.evaluated_candidates} tested · {result.feasible_candidates} shortlisted
          {result.policy_name && ` · ${result.policy_name}`}
        </span>
        <span className="shrink-0 text-[var(--takt-text)]">
          {(result.duration_ms / 1000).toFixed(1)}s
        </span>
      </div>
      {s.optStale && (
        <div className="rounded-[6px] border border-amber-400/25 bg-amber-500/[0.08] px-2.5 py-1.5 text-[10.5px] leading-snug text-amber-200/90">
          {OUTDATED} Run Optimize again before applying one.
        </div>
      )}
      <div className="text-[10.5px] text-[var(--takt-text-2)]">{originOf(result)}</div>
      <ParetoChart
        alternatives={alternatives}
        usualTimeMin={usualTimeMin}
        appliedId={s.appliedParetoId}
        onSelect={(id) => {
          if (!isBlocked) void s.applyParetoAlt(id);
        }}
      />
      {s.appliedParetoId !== null && (
        <button
          type="button"
          disabled={s.isOptimizing}
          onClick={() => void s.restorePreOptimizerNetwork()}
          className="takt-btn-secondary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1 text-[11px] font-medium disabled:opacity-40"
        >
          <RotateCcw className="h-3 w-3" strokeWidth={1.6} />
          Restore Previous Network
        </button>
      )}
      <div className="divide-y divide-white/[0.06] rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
        {alternatives.map((alternative) => (
          <ProposalRow
            key={alternative.id}
            alternative={alternative}
            usualTimeMin={usualTimeMin}
            isBlocked={isBlocked}
          />
        ))}
      </div>
    </div>
  );
}

/** What the numbers of the proposals rest on. */
function originOf(result: OptimizationPayloadDto): string {
  if (result.alternatives.every((a) => a.simulated)) {
    return "Results of a simulated day, compared with the day without transit.";
  }
  return result.used_simulated_roads
    ? "Estimates with road times of the last matching 24h run."
    : "Estimates with assumed traffic. Simulate the proposals to check them.";
}

function ProposalRow({
  alternative,
  usualTimeMin,
  isBlocked,
}: {
  alternative: ParetoAlternativeDto;
  usualTimeMin: number;
  isBlocked: boolean;
}) {
  const s = useStoreFields(
    "appliedParetoId",
    "optStale",
    "isSimulating",
    "simResult",
    "simStale",
    "applyParetoAlt",
    "run24hSimulation",
  );
  const isApplied = s.appliedParetoId === alternative.id;
  const day = isApplied && !s.simStale && !s.isSimulating ? s.simResult : null;
  return (
    <div
      className={`px-2.5 py-2 transition-colors ${
        isApplied ? "bg-white/[0.08]" : "hover:bg-white/[0.035]"
      }`}
    >
      <div className="flex items-center justify-between gap-1.5">
        <div className="flex min-w-0 items-center gap-1.5">
          <span className="font-mono text-[10px] text-[var(--takt-text-3)]">#{alternative.id}</span>
          <span className="truncate text-[11.5px] font-medium text-[var(--takt-text)]">
            {alternative.label}
          </span>
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          <Checks alternative={alternative} day={day} />
          {isApplied ? (
            <button
              type="button"
              disabled={s.isSimulating}
              onClick={() => void s.run24hSimulation()}
              className="takt-btn-primary flex items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-semibold disabled:opacity-40"
              title="Simulate a day with this network and show its traffic on the map"
            >
              <Play className="h-2.5 w-2.5" strokeWidth={2} />
              Run 24h
            </button>
          ) : (
            <button
              type="button"
              disabled={isBlocked}
              onClick={() => void s.applyParetoAlt(alternative.id)}
              title={s.optStale ? OUTDATED : undefined}
              className="takt-btn-secondary rounded-[4px] px-2 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
            >
              Apply
            </button>
          )}
        </div>
      </div>
      <Numbers alternative={alternative} usualTimeMin={usualTimeMin} />
      {day && <DaySummary day={day} />}
    </div>
  );
}

/** Problems of a proposal, from the simulated day on the map if there is one. */
function Checks({
  alternative,
  day,
}: {
  alternative: ParetoAlternativeDto;
  day: SimulationPayload | null;
}) {
  const s = useStoreFields("economicsSummary", "economicsSummaryRunId");
  const { economics, validation } = day
    ? {
        economics: s.economicsSummaryRunId === day.run_id ? s.economicsSummary : null,
        validation: day.verified_validation,
      }
    : { economics: outcomeOf(alternative, 0).economics, validation: alternative.validation };
  const isClean =
    alternative.is_feasible &&
    economics?.within_budget &&
    !day?.depot_shortfall &&
    validation.error_count === 0 &&
    validation.warning_count === 0;
  if (isClean) {
    return (
      <Check
        className="h-3 w-3 text-emerald-400"
        strokeWidth={2}
        aria-label="Within budget, no validation issues"
      />
    );
  }
  return (
    <>
      {isOverBudget(economics) && (
        <span className="text-[10px] font-medium text-amber-300">over budget</span>
      )}
      <Issues validation={validation} />
    </>
  );
}

function isOverBudget(economics: EconomicsSummary | null): boolean {
  return economics !== null && !economics.within_budget;
}

function Issues({ validation }: { validation: ValidationReport }) {
  const { error_count: errors, warning_count: warnings, issues } = validation;
  if (errors + warnings === 0) return null;
  return (
    <span
      className={`text-[10px] font-medium ${errors > 0 ? "text-rose-400" : "text-amber-300"}`}
      title={issues.map((issue) => issue.message).join("\n")}
    >
      {errors > 0 ? `${errors} err` : `${warnings} warn`}
    </span>
  );
}

function Numbers({
  alternative,
  usualTimeMin,
}: {
  alternative: ParetoAlternativeDto;
  usualTimeMin: number;
}) {
  const { transitShare, timeChangeMin, economics } = outcomeOf(alternative, usualTimeMin);
  const estimate = estimateOf(alternative, usualTimeMin);
  const co2 = signed(-economics.annual_co2_saved_tons / 1000, 1);
  const co2Tone = co2.startsWith("−")
    ? "text-emerald-400"
    : co2.startsWith("+")
      ? "text-rose-400"
      : "text-[var(--takt-text-3)]";
  return (
    <div
      className="mt-1.5 grid grid-cols-[auto_auto_1fr] gap-x-2.5 gap-y-0.5 whitespace-nowrap font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums"
      title={
        alternative.simulated
          ? `Estimated by the search: PT ${estimate.transitShare.toFixed(1)}%, ${signed(estimate.timeChangeMin, 2)} min per trip`
          : "Estimated by the search"
      }
    >
      <span className="text-[var(--takt-text)]">PT {transitShare.toFixed(1)}%</span>
      <span>{signed(timeChangeMin, 2)} min/trip</span>
      <span className="text-right text-[var(--takt-text)]">
        {formatUsdM(economics.capex_total_m, 0)} CAP
      </span>
      <span className="text-[var(--takt-text-3)]">
        {alternative.line_count}L / {alternative.depot_count}D
      </span>
      <span className={co2Tone}>{co2}kt CO₂</span>
      <span className={`text-right ${economics.npv_net_cost_m <= 0 ? "text-emerald-400" : ""}`}>
        {formatUsdM(economics.npv_net_cost_m, 0)} NPV
      </span>
    </div>
  );
}

function DaySummary({ day }: { day: SimulationPayload }) {
  const m = day.metrics;
  return (
    <div className="mt-1.5 border-t border-white/10 pt-1.5 text-[10.5px] tabular-nums text-[var(--takt-text-2)]">
      24h · PT {m.transit_share_pct.toFixed(1)}% · {m.avg_travel_time_min.toFixed(1)} min completed
      {day.depot_shortfall > 0 && (
        <div className="text-amber-300">Depot shortfall · {day.depot_shortfall} vehicles</div>
      )}
      <div>
        Unfinished {(m.active_at_midnight + m.deferred_trips).toLocaleString()} · Unreachable{" "}
        {m.unreachable_trips.toLocaleString()}
      </div>
    </div>
  );
}
