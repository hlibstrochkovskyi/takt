import type { Layer } from "@deck.gl/core";
import { LineLayer, PathLayer, ScatterplotLayer } from "@deck.gl/layers";
import type {
  DepotDto,
  PreviewLineDto,
  TransitLineDto,
  TransitMode,
  TransitNetworkSnapshotDto,
  TransitStopDto,
} from "../../ipc/types";
import { useAppStore } from "../../store/appStore";
import { inMetersFrom, tooltip, type LonLatAlt, type Rgba } from "./common";

const STOP_COLORS: Record<TransitMode, Rgba> = {
  Metro: [139, 92, 246, 255],
  Tram: [239, 68, 68, 255],
  Brt: [245, 158, 11, 255],
  Bus: [56, 189, 248, 255],
};
/** Lines that share a street are drawn at slightly different heights, else they flicker. */
const HEIGHT_STEP_M = 0.06;

/** Height of a tunnel below the map. Depths are exaggerated to be visible. */
function tunnelZ(depth: number): number {
  return -Math.max(12, depth * 1.5);
}

/** The line whose profile is shown and the one under the pointer. */
export interface LineFocus {
  selected: number | null;
  hovered: number | null;
  setHovered: (line: number | null) => void;
}

/** What the layers of lines on and below the street have in common. */
function lineProps(focus: LineFocus, describe: (line: TransitLineDto) => string) {
  const focused = focus.selected ?? focus.hovered;
  const showTooltip = tooltip<TransitLineDto>((l) => ({
    title: `${l.name} (${l.mode})`,
    subtitle: `${l.length_km.toFixed(1)} km · ${l.stop_count} stops · ${Math.round(l.peak_headway_s / 60)}m headway`,
    detail: `${describe(l)} · ${l.total_fleet} veh · Click for profile`,
  }));
  return {
    focused,
    /** Fades the other lines while one is in focus. */
    alpha: (line: TransitLineDto, usual: number, faded: { selected: number; hovered: number }) => {
      if (focused === null) return usual;
      if (focused === line.id) return 255;
      return focus.selected !== null ? faded.selected : faded.hovered;
    },
    events: {
      pickable: true,
      onHover: (info: Parameters<typeof showTooltip>[0]) => {
        focus.setHovered(info.object?.id ?? null);
        showTooltip(info);
      },
      onClick: ({ object }: Parameters<typeof showTooltip>[0]) => {
        if (object) void useAppStore.getState().selectLineForProfile(object.id);
      },
    },
  };
}

function surfaceLineLayer(origin: LonLatAlt, lines: TransitLineDto[], focus: LineFocus): Layer {
  const { focused, alpha, events } = lineProps(
    focus,
    (l) => `Max grade ${l.max_grade_pct.toFixed(1)}%`,
  );
  const order = new Map(lines.map((line, i) => [line.id, i]));
  return new PathLayer<TransitLineDto>({
    id: "transit-surface-lines",
    data: lines,
    ...inMetersFrom(origin),
    ...events,
    getPath: (d) => {
      const z = focused === d.id ? 10.5 : 7 + (order.get(d.id) ?? 0) * HEIGHT_STEP_M;
      return d.path_xy_depth.map(([x, y]): LonLatAlt => [x, y, z]);
    },
    getColor: (d) => [...d.color, alpha(d, 242, { selected: 110, hovered: 145 })],
    getWidth: (d) => {
      const usual = d.mode === "Tram" || d.mode === "Brt" ? 9 : 6;
      if (focus.selected === d.id) return Math.max(13, usual + 4);
      return focus.hovered === d.id ? usual + 2.5 : usual;
    },
    widthUnits: "meters",
    widthMinPixels: 2.5,
    widthMaxPixels: 14,
    capRounded: true,
    jointRounded: true,
    updateTriggers: {
      getPath: [focused],
      getColor: [focused, focus.selected],
      getWidth: [focus.selected, focus.hovered],
    },
  });
}

function metroLineLayer(
  origin: LonLatAlt,
  lines: TransitLineDto[],
  focus: LineFocus,
  xray: boolean,
): Layer {
  const { focused, alpha, events } = lineProps(
    focus,
    (l) => `Max depth -${l.max_depth_m.toFixed(0)}m`,
  );
  const order = new Map(lines.map((line, i) => [line.id, i]));
  return new PathLayer<TransitLineDto>({
    id: "transit-metro-lines",
    data: lines,
    ...inMetersFrom(origin),
    ...events,
    getPath: (d) => {
      const top = focused === d.id ? 10.8 : 9 + (order.get(d.id) ?? 0) * HEIGHT_STEP_M;
      return d.path_xy_depth.map(([x, y, depth]): LonLatAlt => [
        x,
        y,
        xray ? tunnelZ(depth) : top,
      ]);
    },
    getColor: (d) => [...d.color, alpha(d, 255, { selected: 120, hovered: 150 })],
    getWidth: (d) => (focus.selected === d.id ? 18 : focus.hovered === d.id ? 15.5 : 13),
    widthUnits: "meters",
    widthMinPixels: 4,
    widthMaxPixels: 16,
    capRounded: true,
    jointRounded: true,
    updateTriggers: {
      getPath: [xray, focused],
      getColor: [focused, focus.selected],
      getWidth: [focus.selected, focus.hovered],
    },
  });
}

function stopEvents(describe: (stop: TransitStopDto) => string) {
  return {
    pickable: true,
    onHover: tooltip<TransitStopDto>((stop) => ({
      title: stop.name,
      subtitle: describe(stop),
      detail: `Vertical access ${Math.round(stop.vertical_access_s)}s · Click to inspect`,
    })),
    onClick: ({ object }: { object?: TransitStopDto }) => {
      const { editorTool, inspectTransitStop } = useAppStore.getState();
      if (object && editorTool === "inspect") inspectTransitStop(object);
    },
  };
}

function shaftLayer(origin: LonLatAlt, stops: TransitStopDto[]): Layer {
  return new LineLayer<TransitStopDto>({
    id: "transit-metro-xray-shafts",
    data: stops,
    ...inMetersFrom(origin),
    getSourcePosition: (d) => [d.x, d.y, 2],
    getTargetPosition: (d) => [d.x, d.y, tunnelZ(d.depth_m)],
    getColor: [192, 132, 252, 235],
    getWidth: 4,
    widthUnits: "pixels",
  });
}

function platformLayer(origin: LonLatAlt, stops: TransitStopDto[]): Layer {
  return new ScatterplotLayer<TransitStopDto>({
    id: "transit-metro-xray-platforms",
    data: stops,
    ...inMetersFrom(origin),
    ...stopEvents((stop) => `Metro Platform · Depth -${stop.depth_m.toFixed(0)}m`),
    getPosition: (d) => [d.x, d.y, tunnelZ(d.depth_m)],
    getRadius: 34,
    radiusMinPixels: 4,
    radiusMaxPixels: 9,
    getFillColor: [250, 250, 250, 240],
    getLineColor: STOP_COLORS.Metro,
    lineWidthMinPixels: 2,
    stroked: true,
  });
}

function entranceLayer(origin: LonLatAlt, stops: TransitStopDto[]): Layer {
  return new ScatterplotLayer<TransitStopDto>({
    id: "transit-metro-surface-portals",
    data: stops,
    ...inMetersFrom(origin),
    ...stopEvents((stop) => `Metro Entrance · Platform -${stop.depth_m.toFixed(0)}m`),
    getPosition: (d) => [d.x, d.y, 3],
    getRadius: 24,
    radiusMinPixels: 4.5,
    radiusMaxPixels: 8,
    getFillColor: [15, 23, 42, 185],
    getLineColor: [244, 244, 245, 235],
    lineWidthMinPixels: 1.5,
    stroked: true,
  });
}

function stopLayer(origin: LonLatAlt, stops: TransitStopDto[]): Layer {
  const level = (stop: TransitStopDto) =>
    stop.depth_m > 0.5 ? `Depth -${stop.depth_m.toFixed(0)}m` : "Street level";
  return new ScatterplotLayer<TransitStopDto>({
    id: "transit-stops",
    data: stops,
    ...inMetersFrom(origin),
    ...stopEvents((stop) => `${stop.mode} Station · ${level(stop)}`),
    getPosition: (d) => [d.x, d.y, 11],
    getRadius: (d) => (d.mode === "Metro" ? 34 : 20),
    radiusMinPixels: 3.5,
    radiusMaxPixels: 9,
    getFillColor: [250, 250, 250, 240],
    getLineColor: (d) => STOP_COLORS[d.mode],
    lineWidthMinPixels: 2,
    stroked: true,
  });
}

function depotLayer(origin: LonLatAlt, depots: DepotDto[]): Layer {
  return new ScatterplotLayer<DepotDto>({
    id: "transit-depots",
    data: depots,
    ...inMetersFrom(origin),
    pickable: true,
    onHover: tooltip((d) => ({
      title: d.name,
      subtitle: `${d.mode} Depot · ${d.capacity_vehicles} vehicles`,
      detail: `Land cost multiplier ${d.land_cost_mult.toFixed(1)}x`,
    })),
    getPosition: (d) => [d.x, d.y, 14],
    getRadius: 55,
    radiusMinPixels: 7,
    radiusMaxPixels: 16,
    getFillColor: [168, 85, 247, 230],
    getLineColor: [254, 240, 138, 255],
    lineWidthMinPixels: 2.5,
    stroked: true,
  });
}

/**
 * The transit network. With x-ray, metro lines lie below the streets. deck.gl draws the layers in
 * order, so these come before the see-through roads, and everything else after them.
 */
export function transitLayers(
  origin: LonLatAlt,
  network: TransitNetworkSnapshotDto,
  focus: LineFocus,
  xray: boolean,
): { underground: Layer[]; surface: Layer[] } {
  const metro = network.lines.filter((line) => line.mode === "Metro");
  const street = network.lines.filter((line) => line.mode !== "Metro");
  const metroStops = network.stops.filter((stop) => stop.mode === "Metro");
  const showsTunnels = xray && metro.length > 0;
  const stops = xray ? network.stops.filter((stop) => stop.mode !== "Metro") : network.stops;

  const underground: Layer[] = [];
  const surface: Layer[] = [];
  if (showsTunnels && metroStops.length > 0) {
    underground.push(platformLayer(origin, metroStops), shaftLayer(origin, metroStops));
  }
  if (street.length > 0) surface.push(surfaceLineLayer(origin, street, focus));
  if (metro.length > 0) {
    (xray ? underground : surface).push(metroLineLayer(origin, metro, focus, xray));
  }
  if (showsTunnels && metroStops.length > 0) surface.push(entranceLayer(origin, metroStops));
  if (stops.length > 0) surface.push(stopLayer(origin, stops));
  if (network.depots.length > 0) surface.push(depotLayer(origin, network.depots));
  return { underground, surface };
}

/** Lines that the optimizer currently considers best. */
export function previewLayer(origin: LonLatAlt, lines: PreviewLineDto[]): Layer {
  return new PathLayer<PreviewLineDto>({
    id: "optimizer-live-preview",
    data: lines,
    ...inMetersFrom(origin),
    getPath: (d) => d.path_xy.map(([x, y]): LonLatAlt => [x, y, 16]),
    getColor: (d) => [...d.color, 185],
    getWidth: (d) => (d.mode === "Metro" ? 15 : 9),
    widthUnits: "meters",
    widthMinPixels: 3,
    widthMaxPixels: 13,
    capRounded: true,
    jointRounded: true,
  });
}

/** Stops of a line that is being drawn, connected up to the pointer. In degrees. */
export function draftLayers(
  stops: [number, number][],
  pointer: [number, number] | null,
): Layer[] {
  if (stops.length === 0) return [];
  const path = pointer ? [...stops, pointer] : stops;
  const points = new ScatterplotLayer<[number, number]>({
    id: "transit-draft-points",
    data: stops,
    getPosition: (d) => d,
    getRadius: 6,
    radiusUnits: "pixels",
    getFillColor: [255, 255, 255, 255],
    getLineColor: [56, 189, 248, 255],
    lineWidthMinPixels: 2.5,
    stroked: true,
  });
  if (path.length < 2) return [points];
  const line = new PathLayer<{ path: [number, number][] }>({
    id: "transit-draft-path",
    data: [{ path }],
    getPath: (d) => d.path,
    getColor: [56, 189, 248, 235],
    getWidth: 5,
    widthUnits: "pixels",
    capRounded: true,
    jointRounded: true,
  });
  return [line, points];
}
