import type { Layer } from "@deck.gl/core";
import { useMemo, useState } from "react";
import type { LoadedCityPayload } from "../ipc/types";
import { useAppStore, useStoreFields } from "../store/appStore";
import { boxLayer, cordonLayer, gatewayLayer, roadLayer, waterLayer } from "./layers/city";
import type { LonLatAlt } from "./layers/common";
import { brushLayer, desireLineLayer, zoneLayer } from "./layers/demand";
import { inspectedStopLayer, linkLayers, reachLayers } from "./layers/inspection";
import { draftLayers, previewLayer, transitLayers } from "./layers/transit";
import { buildRoadPaths } from "./roadColors";

const BIN_S = 900;
const BINS = 96;

export function originOf(city: LoadedCityPayload | null): LonLatAlt | null {
  return city && [city.meta.proj.origin.lon, city.meta.proj.origin.lat, 0];
}

/** Everything that does not move, in the order below and above the vehicles. */
export function useMapLayers(pointer: [number, number] | null): { below: Layer[]; above: Layer[] } {
  const s = useStoreFields(
    "activeCity",
    "layers",
    "colorMode",
    "h3Metric",
    "roadBuffers",
    "edgeLoads",
    "baselineEdgeLoads",
    "simResult",
    "demandBrushes",
    "transitSnapshot",
    "selectedLineId",
    "isochroneResult",
    "selectLinkResult",
    "inspectedStop",
    "cordonEnabled",
    "cordonRadiusM",
    "isOptimizing",
    "optPreviewLines",
    "editorTool",
    "draftWaypoints",
    "selectedBbox",
    "draftBbox",
  );
  // Only the colours of traffic change with the time, and only every quarter of an hour.
  const timeBin = useAppStore((state) =>
    state.colorMode === "congestion" || state.colorMode === "delta"
      ? Math.min(BINS - 1, Math.max(0, Math.floor(state.simTimeSec / BIN_S)))
      : 0,
  );
  const [hoveredLine, setHoveredLine] = useState<number | null>(null);
  const { activeCity: city, layers: visible } = s;
  const { xray } = visible;
  const origin = useMemo(() => originOf(city), [city]);
  const patterns = s.simResult?.patterns;

  const roads = useMemo(() => {
    if (!s.roadBuffers || !origin || !visible.roads) return [];
    const paths = buildRoadPaths(
      s.roadBuffers,
      s.colorMode,
      s.edgeLoads,
      s.baselineEdgeLoads,
      timeBin,
    );
    return [roadLayer(origin, paths, s.colorMode, timeBin, xray)];
  }, [
    origin,
    s.roadBuffers,
    s.colorMode,
    s.edgeLoads,
    s.baselineEdgeLoads,
    timeBin,
    visible.roads,
    xray,
  ]);

  const water = useMemo(
    () =>
      origin && city && visible.water && city.water_bodies.length > 0
        ? [waterLayer(origin, city.water_bodies)]
        : [],
    [origin, city, visible.water],
  );
  const gateways = useMemo(
    () =>
      origin && city && visible.gateways && city.gateways.length > 0
        ? [gatewayLayer(origin, city.gateways)]
        : [],
    [origin, city, visible.gateways],
  );
  const zones = useMemo(
    () =>
      origin && patterns && visible.h3Hexes && patterns.zones.length > 0
        ? [zoneLayer(origin, patterns.zones, s.h3Metric)]
        : [],
    [origin, patterns, visible.h3Hexes, s.h3Metric],
  );
  const desireLines = useMemo(
    () =>
      origin && patterns && visible.desireLines && patterns.top_desire_lines.length > 0
        ? [desireLineLayer(origin, patterns.top_desire_lines)]
        : [],
    [origin, patterns, visible.desireLines],
  );
  const brushes = useMemo(
    () => (origin && s.demandBrushes.length > 0 ? [brushLayer(origin, s.demandBrushes)] : []),
    [origin, s.demandBrushes],
  );
  const reach = useMemo(
    () =>
      origin && visible.isochrone && s.isochroneResult
        ? reachLayers(origin, s.isochroneResult)
        : [],
    [origin, visible.isochrone, s.isochroneResult],
  );
  const transit = useMemo(() => {
    if (!origin || !visible.transit || !s.transitSnapshot) return { underground: [], surface: [] };
    const focus = { selected: s.selectedLineId, hovered: hoveredLine, setHovered: setHoveredLine };
    return transitLayers(origin, s.transitSnapshot, focus, xray);
  }, [origin, visible.transit, s.transitSnapshot, s.selectedLineId, hoveredLine, xray]);
  const cordon = useMemo(
    () => (origin && s.cordonEnabled ? [cordonLayer(origin, s.cordonRadiusM)] : []),
    [origin, s.cordonEnabled, s.cordonRadiusM],
  );
  const preview = useMemo(
    () =>
      origin && s.isOptimizing && s.optPreviewLines.length > 0
        ? [previewLayer(origin, s.optPreviewLines)]
        : [],
    [origin, s.isOptimizing, s.optPreviewLines],
  );
  const link = useMemo(
    () => (origin && s.selectLinkResult ? linkLayers(origin, s.selectLinkResult) : []),
    [origin, s.selectLinkResult],
  );
  const stop = useMemo(
    () => (origin && s.inspectedStop ? [inspectedStopLayer(origin, s.inspectedStop)] : []),
    [origin, s.inspectedStop],
  );
  const box = useMemo(() => {
    const shown = s.draftBbox ?? s.selectedBbox;
    return shown ? [boxLayer(shown, s.draftBbox !== null)] : [];
  }, [s.draftBbox, s.selectedBbox]);
  const isDrawing = s.editorTool.startsWith("draw_");
  const draft = useMemo(
    () => draftLayers(s.draftWaypoints, isDrawing ? pointer : null),
    [s.draftWaypoints, isDrawing, pointer],
  );

  const below = useMemo(
    () => [...transit.underground, ...water, ...zones, ...reach, ...roads, ...cordon],
    [transit, water, zones, reach, roads, cordon],
  );
  const above = useMemo(
    () => [
      ...brushes,
      ...desireLines,
      ...transit.surface,
      ...preview,
      ...link,
      ...stop,
      ...gateways,
      ...box,
      ...draft,
    ],
    [brushes, desireLines, transit, preview, link, stop, gateways, box, draft],
  );
  return { below, above };
}
