import type { Layer } from "@deck.gl/core";
import { ArcLayer, PolygonLayer, ScatterplotLayer } from "@deck.gl/layers";
import type {
  DemandBrushEntry,
  DemandBrushKind,
  DesireLine,
  H3MetricMode,
  H3ZoneSummary,
} from "../../ipc/types";
import { inMetersFrom, tooltip, type LonLatAlt, type Rgb, type Rgba } from "./common";

const TOWER_HEIGHT_M = 290;
const SHOWN_DESIRE_LINES = 80;

const HOUSING: Rgb = [245, 158, 11];
const BALANCED: Rgb = [148, 163, 184];
const JOBS: Rgb = [6, 182, 212];

function mix(from: Rgb, to: Rgb, share: number, alpha: number): Rgba {
  const channel = (i: number) => Math.round(from[i] + (to[i] - from[i]) * share);
  return [channel(0), channel(1), channel(2), alpha];
}

function peopleIn(zone: H3ZoneSummary, metric: H3MetricMode): number {
  if (metric === "residents") return zone.residents;
  if (metric === "jobs") return zone.jobs;
  return zone.residents + zone.jobs;
}

function zoneColor(zone: H3ZoneSummary, metric: H3MetricMode, most: number): Rgba {
  const density = Math.min(1, peopleIn(zone, metric) / most);
  if (metric === "residents") return mix([30, 110, 180], [60, 225, 255], density, 140);
  if (metric === "jobs") return mix([190, 190, 40], [255, 70, 80], density, 150);
  const jobShare = zone.jobs / Math.max(1, zone.residents + zone.jobs);
  const alpha = Math.round(110 + 95 * density);
  return jobShare < 0.5
    ? mix(HOUSING, BALANCED, jobShare * 2, alpha)
    : mix(BALANCED, JOBS, (jobShare - 0.5) * 2, alpha);
}

function describeZone(zone: H3ZoneSummary) {
  const total = zone.residents + zone.jobs;
  const jobs = total > 0 ? Math.round((zone.jobs / total) * 100) : 0;
  const role =
    jobs >= 62 ? "Employment Hub" : jobs <= 38 ? "Residential District" : "Mixed-Use Zone";
  return {
    title: role,
    subtitle: `${zone.residents.toLocaleString()} residents · ${zone.jobs.toLocaleString()} jobs`,
    detail: `${100 - jobs}% Housing / ${jobs}% Jobs`,
  };
}

/** Hexagonal towers whose height shows how many people live or work there. */
export function zoneLayer(origin: LonLatAlt, zones: H3ZoneSummary[], metric: H3MetricMode): Layer {
  const most = zones.reduce((max, zone) => Math.max(max, peopleIn(zone, metric)), 1);
  return new PolygonLayer<H3ZoneSummary>({
    id: "h3-demand-hexes",
    data: zones,
    ...inMetersFrom(origin),
    extruded: true,
    wireframe: false,
    pickable: true,
    onHover: tooltip(describeZone),
    getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y]),
    getElevation: (d) => (peopleIn(d, metric) / most) * TOWER_HEIGHT_M,
    getFillColor: (d) => zoneColor(d, metric, most),
    updateTriggers: { getElevation: [metric, most], getFillColor: [metric, most] },
  });
}

/** Arcs between the zones with the most trips. `lines` starts with the strongest. */
export function desireLineLayer(origin: LonLatAlt, lines: DesireLine[]): Layer {
  const most = Math.max(1, lines[0]?.daily_trips ?? 1);
  return new ArcLayer<DesireLine>({
    id: "demand-desire-lines",
    data: lines.slice(0, SHOWN_DESIRE_LINES),
    ...inMetersFrom(origin),
    getSourcePosition: (d) => [d.from_xy.x, d.from_xy.y, 12],
    getTargetPosition: (d) => [d.to_xy.x, d.to_xy.y, 12],
    getSourceColor: [56, 189, 248, 170],
    getTargetColor: [244, 114, 182, 200],
    getWidth: (d) => 1.2 + (d.daily_trips / most) * 6,
    getHeight: 0.35,
    greatCircle: false,
  });
}

const BRUSH_COLORS: Record<DemandBrushKind, { fill: Rgba; line: Rgba }> = {
  residents: { fill: [245, 158, 11, 48], line: [251, 191, 36, 235] },
  jobs: { fill: [6, 182, 212, 48], line: [34, 211, 238, 235] },
  mixed: { fill: [168, 85, 247, 48], line: [192, 132, 252, 235] },
};

export function brushLayer(origin: LonLatAlt, brushes: DemandBrushEntry[]): Layer {
  return new ScatterplotLayer<DemandBrushEntry>({
    id: "demand-brush-zones",
    data: brushes,
    ...inMetersFrom(origin),
    pickable: true,
    onHover: tooltip((b) => ({
      title: b.label,
      subtitle: `Radius ${Math.round(b.brush.radius_m)} m · ${b.kind}`,
      detail: "Re-run 24h Sim or Optimize to apply demand shift",
    })),
    getPosition: (d) => [d.brush.center.x, d.brush.center.y, 14],
    getRadius: (d) => d.brush.radius_m,
    radiusUnits: "meters",
    stroked: true,
    filled: true,
    lineWidthMinPixels: 2.5,
    getFillColor: (d) => BRUSH_COLORS[d.kind].fill,
    getLineColor: (d) => BRUSH_COLORS[d.kind].line,
  });
}
