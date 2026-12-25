import type {
  EconomicsSummary,
  LoadedCityPayload,
  ScenarioDiff,
  SimulationPayload,
  TransitLineDto,
} from "../ipc/types";
import type { SimRunProvenance } from "../store/session";
import { formatUsdM, withSign } from "./format";

function esc(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

const STYLE = `
  :root { color-scheme: dark; }
  body { margin: 0; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: #09090b; color: #e4e4e7; padding: 32px; line-height: 1.5; }
  .wrap { max-width: 1024px; margin: 0 auto; display: flex; flex-direction: column; gap: 20px; }
  header { display: flex; justify-content: space-between; align-items: flex-end; border-bottom: 1px solid #27272a; padding-bottom: 16px; }
  h1 { margin: 0; font-size: 26px; letter-spacing: -0.02em; }
  h2 { margin: 0 0 12px; font-size: 14px; text-transform: uppercase; letter-spacing: 0.08em; color: #38bdf8; }
  .badge { display: inline-block; padding: 3px 8px; border-radius: 6px; font-size: 11px; font-family: monospace; background: #18181b; border: 1px solid #27272a; color: #34d399; }
  .meta { font-size: 12px; color: #a1a1aa; font-family: monospace; }
  .card { background: #111114; border: 1px solid #27272a; border-radius: 12px; padding: 18px; }
  .grid4 { display: grid; grid-template-columns: repeat(4, 1fr); gap: 12px; }
  .kpi { background: #18181b; border: 1px solid #27272a; border-radius: 8px; padding: 12px; }
  .kpi span { display: block; font-size: 11px; text-transform: uppercase; color: #a1a1aa; margin-bottom: 4px; }
  .kpi strong { font-size: 19px; font-family: monospace; color: #f4f4f5; }
  .pos { color: #34d399 !important; }
  .neg { color: #fb7185 !important; }
  .amber { color: #fbbf24 !important; }
  table { width: 100%; border-collapse: collapse; font-size: 12px; font-family: monospace; }
  th, td { padding: 8px 10px; border-bottom: 1px solid #27272a; text-align: left; }
  th { color: #a1a1aa; font-weight: 600; text-transform: uppercase; font-size: 10px; }
  footer { font-size: 11px; color: #71717a; text-align: center; padding-top: 8px; }
`;

function kpi(label: string, value: string, style = ""): string {
  return `<div class="kpi"><span>${label}</span><strong class="${style}">${value}</strong></div>`;
}

function card(title: string, body: string): string {
  return `<section class="card">
    <h2>${title}</h2>
    ${body}
  </section>`;
}

function dayCard(sim: SimulationPayload, run: SimRunProvenance): string {
  const m = sim.metrics;
  const shares = [m.car_share_pct, m.transit_share_pct, m.bike_share_pct ?? 0, m.walk_share_pct];
  const unfinished = m.active_at_midnight + m.deferred_trips + m.unreachable_trips;
  const cordon = run.cordonEnabled
    ? `Cordon $${run.cordonTollUsd.toFixed(0)} (${(run.cordonRadiusM / 1000).toFixed(1)} km)`
    : "No Cordon";
  const lines = [
    [`Peak fleet incl. spares ${sim.required_fleet}`, `Depot shortfall ${sim.depot_shortfall}`],
    [
      `Completed ${(m.total_trips - unfinished).toLocaleString()}`,
      `In progress ${m.active_at_midnight.toLocaleString()}`,
      `Deferred ${m.deferred_trips.toLocaleString()}`,
      `Unreachable ${m.unreachable_trips.toLocaleString()}`,
    ],
    [
      `Daily Trips: ${m.total_trips.toLocaleString()}`,
      `Transit Riders: ${m.transit_trips.toLocaleString()}`,
      `Congestion Delay: +${(m.congestion_index * 100).toFixed(1)}%`,
      `Equilibrium Gap: ${(m.relative_gap * 100).toFixed(1)}%`,
      cordon,
      `Demand Brushes: ${run.brushCount}`,
    ],
  ];
  return card(
    `24-Hour Simulation · ${m.point_queues ? "Point queues" : "Spillback"}`,
    `<div class="grid4">
      ${kpi("Avg / P90 · completed", `${m.avg_travel_time_min.toFixed(1)} / ${m.p90_travel_time_min.toFixed(1)} min`)}
      ${kpi("Mode Split (Car/PT/Bike/Walk)", `${shares.map((share) => share.toFixed(0)).join(" / ")}%`)}
      ${kpi("Avg Car Speed", `${m.avg_car_speed_kmh.toFixed(1)} km/h`, "amber")}
      ${kpi("Total Daily Car VKT", `${Math.round(m.total_vkt_km).toLocaleString()} km`)}
    </div>
    <div class="meta" style="margin-top:12px">${lines.map((line) => line.join(" · ")).join("<br>")}</div>`,
  );
}

function comparisonCard(diff: ScenarioDiff): string {
  const minutes = diff.delta_avg_travel_time_min;
  const noTime = diff.model_changed ? "Model changed" : "No match";
  const share = diff.delta_transit_share_pct;
  const vkt = Math.round(diff.delta_car_vkt_km);
  const cost = diff.delta_npv_net_m;
  const badge = diff.demand_changed
    ? ` <span class="badge" style="color:#fbbf24;margin-left:8px">DEMAND CHANGED (${esc(diff.candidate_name)})</span>`
    : "";
  return card(
    `Change vs ${esc(diff.baseline_name)}${badge}`,
    `<div class="grid4">
      ${kpi(`Δ Time · ${diff.matched_trips.toLocaleString()} matched trips`, minutes === null ? noTime : `${withSign(minutes, 2)} min`)}
      ${kpi("Δ Transit Share", `${withSign(share, 1)} pp`, share >= 0 ? "pos" : "neg")}
      ${kpi("Δ Car VKT", `${vkt >= 0 ? "+" : ""}${vkt.toLocaleString()} km`, vkt <= 0 ? "pos" : "neg")}
      ${kpi("Δ Net Cost (NPV)", formatUsdM(cost, 1, true), cost <= 0 ? "pos" : "amber")}
    </div>`,
  );
}

function costsCard(costs: EconomicsSummary): string {
  return card(
    `Costs over ${costs.horizon_years} Years`,
    `<div class="grid4">
      ${kpi("Total CAPEX", formatUsdM(costs.capex_total_m), "amber")}
      ${kpi("Annual OPEX", `${formatUsdM(costs.annual_opex_m)}/yr`)}
      ${kpi("Farebox Revenue", `${formatUsdM(costs.annual_farebox_m)}/yr`, "pos")}
      ${kpi(`Net ${costs.horizon_years}y Cost`, formatUsdM(costs.npv_net_cost_m), costs.npv_net_cost_m <= 0 ? "pos" : "")}
    </div>`,
  );
}

function lineRow(line: TransitLineDto, sim: SimulationPayload, costs: EconomicsSummary | null) {
  const riders = sim.metrics.line_ridership.find((r) => r.line_id === line.id);
  const cost = costs?.lines.find((c) => c.line_id === line.id);
  const service = line.scheduled_runs
    ? `${line.scheduled_runs} runs`
    : `${Math.round(line.peak_headway_s / 60)} min`;
  const cells = [
    `<strong>${esc(line.name)}</strong>`,
    esc(line.mode),
    `${line.length_km.toFixed(1)} km`,
    line.stop_count,
    service,
    (riders?.daily_boardings ?? 0).toLocaleString(),
    `${((riders?.peak_load_factor ?? 0) * 100).toFixed(0)}%`,
    cost ? formatUsdM(cost.total_capex_m) : "–",
    cost ? `${formatUsdM(cost.annual_opex_m)}/yr` : "–",
  ];
  return `<tr>${cells.map((cell) => `<td>${cell}</td>`).join("")}</tr>`;
}

function networkCard(
  lines: TransitLineDto[],
  sim: SimulationPayload,
  costs: EconomicsSummary | null,
): string {
  const title = `Public Transit Network (${lines.length} Lines)`;
  if (lines.length === 0) return card(title, `<div class="meta">No public transit.</div>`);
  const columns = ["Line", "Mode", "Length", "Stops", "Service", "Boardings", "Peak Load", "CAPEX", "OPEX"];
  return card(
    title,
    `<table>
      <thead><tr>${columns.map((column) => `<th>${column}</th>`).join("")}</tr></thead>
      <tbody>${lines.map((line) => lineRow(line, sim, costs)).join("\n")}</tbody>
    </table>`,
  );
}

/** Results of the latest simulation as one HTML file without external parts. */
export function buildReportHtml({
  city,
  sim,
  run,
  economics,
  diff,
}: {
  city: LoadedCityPayload;
  sim: SimulationPayload;
  run: SimRunProvenance;
  economics: EconomicsSummary | null;
  diff: ScenarioDiff | null;
}): string {
  const name = esc(city.meta.name);
  const facts = [
    `Area ${city.meta.area_km2.toFixed(1)} km²`,
    `${(city.stats.num_nodes / 1000).toFixed(1)}k nodes`,
    `${(city.stats.num_edges / 1000).toFixed(1)}k edges`,
    `Simulated Population ${run.population.toLocaleString()} (1:${sim.agent_scale})`,
  ];
  const created = new Date().toISOString().replace("T", " ").slice(0, 19);
  const cards = [
    dayCard(sim, run),
    diff && comparisonCard(diff),
    economics && economics.lines.length > 0 && costsCard(economics),
    networkCard(run.transitSnapshot?.lines ?? [], sim, economics),
  ];
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Takt — ${name}</title>
<style>${STYLE}</style>
</head>
<body>
<div class="wrap">
  <header>
    <div>
      <span class="badge">TAKT</span>
      <h1>${name} — Traffic and Transit</h1>
      <div class="meta">${facts.join(" · ")}</div>
    </div>
    <div class="meta">${created} UTC</div>
  </header>
  ${cards.filter(Boolean).join("\n  ")}
  <footer>Created with Takt</footer>
</div>
</body>
</html>`;
}
