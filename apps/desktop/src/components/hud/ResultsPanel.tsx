import { type ReactNode, useState } from "react";
import type {
  EconomicsSummary,
  IsochroneResult,
  LoadedCityPayload,
  ScenarioDiff,
  SimMetrics,
  SimulationPayload,
} from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { hasNoElevation } from "../../store/cities";
import { formatClock, formatUsdM, withSign } from "../../utils/format";
import { CloseButton, FoldButton, Metric, Row, SectionHeader } from "../ui";
import { HourlyChart } from "./HourlyChart";

const GOOD = "text-emerald-400";
const BAD = "text-rose-400";
const WARNING = "text-amber-300";
const PLAIN = "text-[var(--takt-text)]";

const SHOWN_LINES = 6;
const MORNING_PEAK_S = 8 * 3600;

/** Results of the simulated day, the comparison with the baseline and the costs. */
export function ResultsPanel({ city }: { city: LoadedCityPayload }) {
  const s = useStoreFields(
    "simResult",
    "simStale",
    "scenarioDiff",
    "isochroneResult",
    "economicsSummary",
  );
  const diff = s.simStale ? null : s.scenarioDiff;
  const costs = s.economicsSummary?.lines.length ? s.economicsSummary : null;
  const isEmpty = !s.simResult && !s.isochroneResult && !costs;
  return (
    <div className="space-y-3 divide-y divide-white/[0.07] *:not-last:pb-2.5">
      {isEmpty && <EmptyState />}
      {diff && <DiffSection diff={diff} />}
      {s.simResult && <DaySection result={s.simResult} stale={s.simStale} />}
      {s.isochroneResult && <ReachSection reach={s.isochroneResult} />}
      {costs && <CostSection costs={costs} />}
      <TelemetrySection city={city} result={s.simResult} />
    </div>
  );
}

function EmptyState() {
  return (
    <div className="rounded-[6px] border border-dashed border-white/[0.1] px-3 py-4 text-center space-y-1">
      <div className="text-[11.5px] font-medium text-[var(--takt-text)]">
        No simulation data yet
      </div>
      <p className="text-[11px] text-[var(--takt-text-3)]">
        Click <span className="text-[var(--takt-text-2)]">Run 24h</span> on the left to simulate
        traffic, or switch to <span className="text-[var(--takt-text-2)]">Optimize</span>.
      </p>
    </div>
  );
}

function DiffSection({ diff }: { diff: ScenarioDiff }) {
  const { clearBaselineA } = useStoreFields("clearBaselineA");
  const minutes = diff.delta_avg_travel_time_min;
  const share = diff.delta_transit_share_pct;
  const vkt = Math.round(diff.delta_car_vkt_km);
  const timeTone = minutes === null ? WARNING : minutes <= 0 ? GOOD : BAD;
  return (
    <div className="space-y-2">
      <SectionHeader
        title={`Diff vs ${diff.baseline_name}`}
        right={
          <div className="flex items-center gap-1">
            {diff.demand_changed && (
              <span
                className="rounded-[4px] bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-200"
                title={diff.candidate_name}
              >
                Demand Δ
              </span>
            )}
            <CloseButton
              small
              label="Unpin Baseline A"
              title="Unpin Baseline A"
              onClick={() => void clearBaselineA()}
            />
          </div>
        }
      />
      <div className="grid grid-cols-2 gap-x-3 gap-y-1.5 font-mono tabular-nums">
        <Metric
          label={`Matched time · ${diff.matched_trips.toLocaleString()} trips`}
          tone={timeTone}
        >
          {minutes !== null
            ? `${withSign(minutes, 1)} min`
            : diff.model_changed
              ? "Model changed"
              : "No match"}
        </Metric>
        <Metric label="Transit Share" tone={share >= 0 ? GOOD : BAD}>
          {withSign(share, 1)} pp
        </Metric>
        <Metric label="Car VKT" tone={vkt <= 0 ? GOOD : BAD}>
          {vkt >= 0 ? "+" : ""}
          {vkt.toLocaleString()} km
        </Metric>
        <Metric
          label="Net Cost (NPV)"
          title="Change of the discounted costs less the fares. Negative if the fares outweigh the costs."
          tone={diff.delta_npv_net_m <= 0 ? GOOD : PLAIN}
        >
          {formatUsdM(diff.delta_npv_net_m, 0, true)}
        </Metric>
      </div>
    </div>
  );
}

function DaySection({ result, stale }: { result: SimulationPayload; stale: boolean }) {
  const m = result.metrics;
  return (
    <div className="space-y-2.5">
      <SectionHeader
        title={m.point_queues ? "24h · Point queues" : "24h · Spillback"}
        right={
          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
            1:{result.agent_scale} scale
          </span>
        }
      />
      <Completeness result={result} stale={stale} />
      <div className="grid grid-cols-2 gap-x-3 gap-y-2 font-mono tabular-nums">
        <Metric label="Avg / P90 · completed">
          {m.avg_travel_time_min.toFixed(1)}
          <Quiet> / </Quiet>
          {m.p90_travel_time_min.toFixed(1)}m
        </Metric>
        <Metric label="Car / PT / Bike / Walk">
          {m.car_share_pct.toFixed(0)}
          <Quiet>/</Quiet>
          {m.transit_share_pct.toFixed(0)}
          <Quiet>/</Quiet>
          {(m.bike_share_pct ?? 0).toFixed(0)}
          <Quiet>/</Quiet>
          {m.walk_share_pct.toFixed(0)}%
        </Metric>
        <Metric label="Avg Car Speed">
          {m.avg_car_speed_kmh.toFixed(1)} <Quiet>km/h</Quiet>
        </Metric>
        <Metric label="Delay Index" tone={m.congestion_index > 1.5 ? BAD : PLAIN}>
          +{(m.congestion_index * 100).toFixed(0)}%
        </Metric>
      </div>
      <TripTable metrics={m} />
      <HourlyChart metrics={m} />
      {m.line_ridership.length > 0 && <Ridership metrics={m} />}
    </div>
  );
}

function Quiet({ children }: { children: ReactNode }) {
  return <span className="font-normal text-[var(--takt-text-3)]">{children}</span>;
}

/** Whether the result can be trusted: the equilibrium and the trips that did not arrive. */
function Completeness({ result, stale }: { result: SimulationPayload; stale: boolean }) {
  const m = result.metrics;
  const unfinished = m.active_at_midnight + m.deferred_trips + m.unreachable_trips;
  const completed = m.total_trips - unfinished;
  return (
    <div className="text-[11px] tabular-nums text-[var(--takt-text-2)]">
      {stale && <div className={WARNING}>Previous run · inputs changed</div>}
      <div title="How much longer drivers are on the road than on the fastest routes. Zero in a user equilibrium.">
        Equilibrium gap {(m.relative_gap * 100).toFixed(1)}%
      </div>
      {result.required_fleet > 0 && (
        <div className={result.depot_shortfall ? WARNING : ""}>
          Peak fleet incl. spares {result.required_fleet} · Depot shortfall{" "}
          {result.depot_shortfall}
        </div>
      )}
      <div>
        Completed {completed.toLocaleString()} / {m.total_trips.toLocaleString()}
      </div>
      <div className={unfinished > 0 ? WARNING : ""}>
        In progress {m.active_at_midnight.toLocaleString()} · Deferred{" "}
        {m.deferred_trips.toLocaleString()} · Unreachable {m.unreachable_trips.toLocaleString()}
      </div>
    </div>
  );
}

function TripTable({ metrics: m }: { metrics: SimMetrics }) {
  return (
    <div className="grid grid-cols-2 gap-y-1 border-t border-white/[0.06] pt-2 font-mono text-[10.5px] tabular-nums">
      <Row label="Daily Trips">{m.total_trips.toLocaleString()}</Row>
      <Row label="Car VKT">{Math.round(m.total_vkt_km).toLocaleString()} km</Row>
      <Row label="Transit Riders">{m.transit_trips.toLocaleString()}</Row>
      {m.transit_trips > 0 && (
        <>
          <Row label="PT Avg / Transfers">
            {m.avg_transit_time_min.toFixed(1)}m · {m.avg_transit_transfers.toFixed(2)}
          </Row>
          <Row label="Peak Crowding">
            {(m.peak_crowding_ratio * 100).toFixed(0)}% · {m.denied_boardings} denied
          </Row>
        </>
      )}
    </div>
  );
}

function Ridership({ metrics }: { metrics: SimMetrics }) {
  return (
    <div className="space-y-1 border-t border-white/[0.06] pt-2">
      <div className="text-[10.5px] font-medium text-[var(--takt-text-2)]">Line Ridership</div>
      {metrics.line_ridership.slice(0, SHOWN_LINES).map((line) => (
        <div
          key={line.line_id}
          className="flex items-center justify-between font-mono text-[10.5px] tabular-nums"
        >
          <span className="truncate text-[var(--takt-text)]">{line.name}</span>
          <span className="shrink-0 text-[var(--takt-text-2)]">
            {line.daily_boardings.toLocaleString()} ·{" "}
            <span className={line.peak_load_factor > 1 ? BAD : PLAIN}>
              {(line.peak_load_factor * 100).toFixed(0)}%
            </span>
          </span>
        </div>
      ))}
    </div>
  );
}

function ReachSection({ reach }: { reach: IsochroneResult }) {
  const s = useStoreFields(
    "isochroneMode",
    "setIsochroneMode",
    "setIsochroneDepS",
    "clearIsochrone",
  );
  const otherMode = s.isochroneMode === "Transit" ? "Car" : "Transit";
  const bands = [
    { limit: 15, percent: reach.pct_buildings_15m, tone: GOOD },
    { limit: 30, percent: reach.pct_buildings_30m, tone: WARNING },
    { limit: 45, percent: reach.pct_buildings_45m, tone: PLAIN },
  ];
  return (
    <div className="space-y-2">
      <SectionHeader
        title={`Reach · ${reach.mode} ${formatClock(reach.dep_s)}`}
        right={
          <div className="flex items-center gap-1">
            {Math.abs(reach.dep_s - MORNING_PEAK_S) > 600 && (
              <button
                type="button"
                onClick={() => void s.setIsochroneDepS(MORNING_PEAK_S)}
                className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 font-mono text-[10px]"
                title="Compute again for the morning peak"
              >
                {formatClock(MORNING_PEAK_S)}
              </button>
            )}
            <button
              type="button"
              onClick={() => void s.setIsochroneMode(otherMode)}
              className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10px]"
            >
              {otherMode}
            </button>
            <CloseButton small label="Clear reachability isochrone" onClick={s.clearIsochrone} />
          </div>
        }
      />
      <div className="grid grid-cols-3 divide-x divide-white/[0.07] rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] py-1.5 text-center font-mono tabular-nums">
        {bands.map(({ limit, percent, tone }) => (
          <Metric key={limit} label={`≤${limit}m`} tone={tone}>
            {percent.toFixed(0)}%
          </Metric>
        ))}
      </div>
    </div>
  );
}

function CostSection({ costs }: { costs: EconomicsSummary }) {
  const { econParams } = useStoreFields("econParams");
  return (
    <div className="space-y-1.5">
      <SectionHeader
        title={`Economics · ${costs.horizon_years}y`}
        right={
          econParams.realistic_budget && (
            <span className={`text-[10px] font-medium ${costs.within_budget ? GOOD : BAD}`}>
              {costs.within_budget ? "In Cap" : "Over Cap"}
            </span>
          )
        }
      />
      <div className="grid grid-cols-2 gap-y-1 font-mono text-[10.5px] tabular-nums">
        <Row label="CAPEX">{formatUsdM(costs.capex_total_m)}</Row>
        <Row label="Annual OPEX">{formatUsdM(costs.annual_opex_m)}/yr</Row>
        {costs.annual_farebox_m > 0 && (
          <Row label="Farebox" tone={GOOD}>
            {formatUsdM(-costs.annual_farebox_m)}/yr
          </Row>
        )}
        <Row label="Net Subsidy" tone={costs.net_annual_subsidy_m <= 0 ? GOOD : PLAIN}>
          {formatUsdM(costs.net_annual_subsidy_m)}/yr
        </Row>
        <Row
          label={`Net ${costs.horizon_years}y Cost`}
          tone={`font-semibold ${costs.npv_net_cost_m <= 0 ? GOOD : PLAIN}`}
        >
          {formatUsdM(costs.npv_net_cost_m)}
        </Row>
        <Row label="Transit CO₂">{(costs.annual_transit_co2_tons / 1000).toFixed(1)} kt/yr</Row>
      </div>
    </div>
  );
}

/** Size of the road graph, some internals of the simulation and how long the stages took. */
function TelemetrySection({
  city,
  result,
}: {
  city: LoadedCityPayload;
  result: SimulationPayload | null;
}) {
  const [open, setOpen] = useState(false);
  const { stats } = city;
  const thousands = (n: number, digits: number) => `${(n / 1000).toFixed(digits)}k`;
  return (
    <div>
      <FoldButton
        open={open}
        onToggle={() => setOpen(!open)}
        title="Telemetry"
        right={`${thousands(stats.num_edges, 0)} edges`}
      />
      {open && (
        <div className="mt-1.5 grid grid-cols-2 gap-y-0.5 font-mono text-[10.5px] tabular-nums">
          <Row label="Nodes / Edges">
            {thousands(stats.num_nodes, 1)} / {thousands(stats.num_edges, 1)}
          </Row>
          {hasNoElevation(city) ? (
            <Row label="Elevation" tone={WARNING}>
              no data, flat
            </Row>
          ) : (
            <Row label="Elevation">
              {stats.min_elev_m.toFixed(0)}–{stats.max_elev_m.toFixed(0)}m
            </Row>
          )}
          {result && (
            <>
              <Row label="Shifted departures">
                {result.metrics.shifted_departures.toLocaleString()}
              </Row>
              <Row label="Queue exchanges">{result.metrics.gridlock_releases.toLocaleString()}</Row>
            </>
          )}
          {(result ?? city).timings.map((t) => (
            <Row key={t.stage} label={t.stage}>
              {t.duration_ms.toFixed(1)} ms
            </Row>
          ))}
        </div>
      )}
    </div>
  );
}
