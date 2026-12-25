import type { Layer } from "@deck.gl/core";
import { PathLayer, PolygonLayer, ScatterplotLayer } from "@deck.gl/layers";
import type { BBox, GatewayDto, RoadColorMode, WaterDto } from "../../ipc/types";
import type { RoadPaths } from "../roadColors";
import { inMetersFrom, type LonLatAlt } from "./common";

export function waterLayer(origin: LonLatAlt, water: WaterDto[]): Layer {
  return new PolygonLayer<WaterDto>({
    id: "city-water-bodies",
    data: water,
    ...inMetersFrom(origin),
    getPolygon: (d) => d.polygon,
    getFillColor: (d) => (d.is_river ? [14, 116, 144, 95] : [30, 64, 175, 80]),
    getLineColor: [56, 189, 248, 160],
    lineWidthMinPixels: 1,
    stroked: true,
    filled: true,
  });
}

/** The id stays the same for all colours, so that deck.gl keeps the geometry on the GPU. */
export function roadLayer(
  origin: LonLatAlt,
  paths: RoadPaths,
  colorMode: RoadColorMode,
  timeBin: number,
  xray: boolean,
): Layer {
  const colors = [colorMode, timeBin, paths];
  return new PathLayer({
    id: "city-roads",
    data: paths,
    ...inMetersFrom(origin),
    widthUnits: "meters",
    widthMinPixels: 1,
    widthMaxPixels: 9,
    capRounded: false,
    jointRounded: false,
    opacity: xray ? 0.34 : 0.88,
    updateTriggers: { getColor: colors, getWidth: colors },
  });
}

export function gatewayLayer(origin: LonLatAlt, gateways: GatewayDto[]): Layer {
  return new ScatterplotLayer<GatewayDto>({
    id: "city-gateways",
    data: gateways,
    ...inMetersFrom(origin),
    getPosition: (d) => [d.x, d.y, 4],
    getRadius: (d) => 22 + d.inflow_weight * 8,
    radiusMinPixels: 5,
    radiusMaxPixels: 14,
    getFillColor: [245, 158, 11, 225],
    getLineColor: [255, 255, 255, 230],
    lineWidthMinPixels: 1.5,
    stroked: true,
  });
}

export function cordonLayer(origin: LonLatAlt, radiusM: number): Layer {
  return new ScatterplotLayer<{ radius: number }>({
    id: "congestion-cordon-ring",
    data: [{ radius: radiusM }],
    ...inMetersFrom(origin),
    getPosition: [0, 0, 10],
    getRadius: (d) => d.radius,
    radiusUnits: "meters",
    stroked: true,
    filled: true,
    lineWidthMinPixels: 3,
    getFillColor: [244, 63, 94, 28],
    getLineColor: [251, 113, 133, 225],
  });
}

/** The area that the user selected for an import, in degrees. */
export function boxLayer(box: BBox, isDraft: boolean): Layer {
  const { min_lon, min_lat, max_lon, max_lat } = box;
  const ring: [number, number][] = [
    [min_lon, min_lat],
    [max_lon, min_lat],
    [max_lon, max_lat],
    [min_lon, max_lat],
    [min_lon, min_lat],
  ];
  return new PolygonLayer<{ polygon: [number, number][] }>({
    id: "selection-bbox",
    data: [{ polygon: ring }],
    getPolygon: (d) => d.polygon,
    getFillColor: [56, 189, 248, isDraft ? 45 : 18],
    getLineColor: [56, 189, 248, 235],
    lineWidthMinPixels: 2,
    stroked: true,
    filled: true,
    updateTriggers: { getFillColor: [isDraft] },
  });
}
