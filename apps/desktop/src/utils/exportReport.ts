import type {
  EconomicsSummary,
  LoadedCityPayload,
  ScenarioDiff,
  SimulationPayload,
  TransitNetworkSnapshotDto,
} from "../ipc/types";

function esc(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

/**
 * Generates a self-contained dark-mode Takt Urban Mobility Case Study HTML report
 * comparing Scenario A vs Scenario B, KPIs, Economics, and Transit Network breakdown.
 */
export function buildTaktCaseStudyHtml(params: {
  city: LoadedCityPayload;
  sim: SimulationPayload;
  transit: TransitNetworkSnapshotDto | null;
  economics: EconomicsSummary | null;
  diff: ScenarioDiff | null;
  population: number;
  cordonEnabled: boolean;
  cordonTollUsd: number;
  cordonRadiusM: number;
  brushCount: number;
}): string {
  const {
    city,
    sim,
    transit,
    economics,
    diff,
    population,
    cordonEnabled,
    cordonTollUsd,
    cordonRadiusM,
    brushCount,
  } = params;
  const m = sim.metrics;
  const generatedAt = new Date().toISOString().replace("T", " ").slice(0, 19) + " UTC";

  const linesRows = (transit?.lines ?? [])
    .map((l) => {
      const rid = m.line_ridership.find((r) => r.line_id === l.id);
      const econ = economics?.lines.find((e) => e.line_id === l.id);
      return `<tr>
        <td><strong>${esc(l.name)}</strong></td>
        <td>${esc(l.mode)}</td>
        <td>${l.length_km.toFixed(1)} km</td>
        <td>${l.stop_count}</td>
        <td>${l.scheduled_runs ? l.scheduled_runs + " runs" : Math.round(l.peak_headway_s / 60) + " min"}</td>
        <td>${(rid?.daily_boardings ?? 0).toLocaleString()}</td>
        <td>${((rid?.peak_load_factor ?? 0) * 100).toFixed(0)}%</td>
        <td>$${(econ?.total_capex_m ?? 0).toFixed(1)}M</td>
        <td>$${(econ?.annual_opex_m ?? 0).toFixed(1)}M/yr</td>
      </tr>`;
    })
    .join("\n");

function formatUsdM(val: number, decimals = 1, showPlus = false): string {
  const abs = Math.abs(val).toFixed(decimals);
  if (val < -1e-6) return `-$${abs}M`;
  if (showPlus && val > 1e-6) return `+$${abs}M`;
  return `$${abs}M`;
}

  const diffSection = diff
    ? `<section class="card">
        <h2>A/B Scenario Impact vs ${esc(diff.baseline_name)}${diff.demand_changed ? ` <span class="badge" style="color:#fbbf24;margin-left:8px">DEMAND CHANGED (${esc(diff.candidate_name)})</span>` : ""}</h2>
        <div class="grid4">
          <div class="kpi"><span>Δ Time · ${diff.matched_trips.toLocaleString()} matched trips</span><strong>${diff.delta_avg_travel_time_min === null ? (diff.model_changed ? "Model changed" : "No match") : diff.delta_avg_travel_time_min.toFixed(2) + " min"}</strong></div>
          <div class="kpi"><span>Δ Transit Share</span><strong class="${diff.delta_transit_share_pct >= 0 ? "pos" : "neg"}">${diff.delta_transit_share_pct >= 0 ? "+" : ""}${diff.delta_transit_share_pct.toFixed(1)} pp</strong></div>
          <div class="kpi"><span>Δ Car VKT</span><strong class="${diff.delta_car_vkt_km <= 0 ? "pos" : "neg"}">${diff.delta_car_vkt_km >= 0 ? "+" : ""}${Math.round(diff.delta_car_vkt_km).toLocaleString()} km</strong></div>
          <div class="kpi"><span>Δ Net Cost (NPV)</span><strong class="${diff.delta_npv_net_m <= 0 ? "pos" : "amber"}">${formatUsdM(diff.delta_npv_net_m, 1, true)}</strong></div>
        </div>
      </section>`
    : "";

  const econSection =
    economics && economics.lines.length > 0
      ? `<section class="card">
          <h2>Financial Economics (${economics.horizon_years}-Year Horizon)</h2>
          <div class="grid4">
            <div class="kpi"><span>Total CAPEX</span><strong class="amber">${formatUsdM(economics.capex_total_m, 1)}</strong></div>
            <div class="kpi"><span>Annual OPEX</span><strong>${formatUsdM(economics.annual_opex_m, 1)}/yr</strong></div>
            <div class="kpi"><span>Farebox Revenue</span><strong class="pos">-${formatUsdM(economics.annual_farebox_m, 1)}/yr</strong></div>
            <div class="kpi"><span>Net ${economics.horizon_years}y Cost</span><strong class="${economics.npv_net_cost_m <= 0 ? "pos" : ""}">${formatUsdM(economics.npv_net_cost_m, 1)}</strong></div>
          </div>
        </section>`
      : "";

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Takt Case Study — ${esc(city.meta.name)}</title>
<style>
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
</style>
</head>
<body>
<div class="wrap">
  <header>
    <div>
      <span class="badge">TAKT v2.0 CASE STUDY</span>
      <h1>${esc(city.meta.name)} — Urban Mobility &amp; Transit Analysis</h1>
      <div class="meta">Area ${city.meta.area_km2.toFixed(1)} km² · ${(city.stats.num_nodes / 1000).toFixed(1)}k nodes · ${(city.stats.num_edges / 1000).toFixed(1)}k edges · Simulated Population ${population.toLocaleString()} (1:${sim.agent_scale})</div>
    </div>
    <div class="meta">${generatedAt}</div>
  </header>

  <section class="card">
    <h2>24-Hour Simulation · ${m.point_queues ? "Point queues" : "Spillback"}</h2>
    <div class="grid4">
      <div class="kpi"><span>Avg / P90 · completed</span><strong>${m.avg_travel_time_min.toFixed(1)} / ${m.p90_travel_time_min.toFixed(1)} m</strong></div>
      <div class="kpi"><span>Mode Split (Car/PT/Bike/Walk)</span><strong>${m.car_share_pct.toFixed(0)} / ${m.transit_share_pct.toFixed(0)} / ${(m.bike_share_pct ?? 0).toFixed(0)} / ${m.walk_share_pct.toFixed(0)}%</strong></div>
      <div class="kpi"><span>Avg Car Speed</span><strong class="amber">${m.avg_car_speed_kmh.toFixed(1)} km/h</strong></div>
      <div class="kpi"><span>Total Daily Car VKT</span><strong>${Math.round(m.total_vkt_km).toLocaleString()} km</strong></div>
    </div>
    <div class="meta" style="margin-top:12px">
      Peak fleet incl. spares ${sim.required_fleet} · Depot shortfall ${sim.depot_shortfall}<br>
      Completed ${(m.total_trips-m.active_at_midnight-m.deferred_trips-m.unreachable_trips).toLocaleString()} · In progress ${m.active_at_midnight.toLocaleString()} · Deferred ${m.deferred_trips.toLocaleString()} · Unreachable ${m.unreachable_trips.toLocaleString()}<br>
      Daily Trips: ${m.total_trips.toLocaleString()} · Transit Riders: ${m.transit_trips.toLocaleString()} · Congestion Delay: +${(m.congestion_index * 100).toFixed(1)}% · Equilibrium Gap: ${(m.relative_gap * 100).toFixed(1)}% · Policy: ${cordonEnabled ? `Cordon $${cordonTollUsd.toFixed(0)} (${(cordonRadiusM / 1000).toFixed(1)} km)` : "No Cordon"} · Demand Brushes: ${brushCount}
    </div>
  </section>

  ${diffSection}
  ${econSection}

  <section class="card">
    <h2>Public Transit Network (${transit?.lines.length ?? 0} Lines)</h2>
    ${
      (transit?.lines.length ?? 0) > 0
        ? `<table>
            <thead><tr><th>Line</th><th>Mode</th><th>Length</th><th>Stops</th><th>Service</th><th>Boardings</th><th>Peak Load</th><th>CAPEX</th><th>OPEX</th></tr></thead>
            <tbody>${linesRows}</tbody>
          </table>`
        : `<div class="meta">No public transit lines active (Car + Bike + Walk baseline scenario).</div>`
    }
  </section>

  <footer>Generated locally by Takt v2.0 Open-Source Urban Mobility &amp; Transit Lab</footer>
</div>
</body>
</html>`;
}

export function triggerHtmlDownload(filename: string, html: string): void {
  const blob = new Blob([html], { type: "text/html;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
