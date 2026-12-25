import type { Layer } from "@deck.gl/core";
import { ArcLayer, LineLayer, PolygonLayer, ScatterplotLayer } from "@deck.gl/layers";
import type {
  IsochroneHex,
  IsochroneResult,
  MetersXY,
  SelectLinkEdgeDto,
  SelectLinkOdDto,
  SelectLinkResultDto,
  TransitStopDto,
} from "../../ipc/types";
import { inMetersFrom, type LonLatAlt, type Rgba } from "./common";

/** Areas within 15, 30 and 45 minutes. */
const BANDS: { fill: Rgba; line: Rgba }[] = [
  { fill: [16, 185, 129, 68], line: [52, 211, 153, 145] },
  { fill: [245, 158, 11, 52], line: [251, 191, 36, 120] },
  { fill: [244, 63, 94, 40], line: [251, 113, 133, 95] },
];

export function reachLayers(origin: LonLatAlt, reach: IsochroneResult): Layer[] {
  if (reach.hexes.length === 0) return [];
  return [
    new PolygonLayer<IsochroneHex>({
      id: "isochrone-hexes",
      data: reach.hexes,
      ...inMetersFrom(origin),
      getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y, 1.5]),
      getFillColor: (d) => BANDS[Math.min(d.band, 2)].fill,
      getLineColor: (d) => BANDS[Math.min(d.band, 2)].line,
      lineWidthMinPixels: 1,
      stroked: true,
      filled: true,
    }),
    new ScatterplotLayer<MetersXY>({
      id: "isochrone-origin-pin",
      data: [reach.origin_xy],
      ...inMetersFrom(origin),
      getPosition: (d) => [d.x, d.y, 12],
      getRadius: 48,
      radiusMinPixels: 7,
      radiusMaxPixels: 16,
      getFillColor: [255, 255, 255, 245],
      getLineColor: [16, 185, 129, 255],
      lineWidthMinPixels: 3,
      stroked: true,
    }),
  ];
}

/** Where the cars on one road come from and go to. */
export function linkLayers(origin: LonLatAlt, link: SelectLinkResultDto): Layer[] {
  if (link.bundle_edges.length === 0) return [];
  const roads = new LineLayer<SelectLinkEdgeDto>({
    id: "select-link-bundle",
    data: link.bundle_edges,
    ...inMetersFrom(origin),
    getSourcePosition: (d) => [d.x0, d.y0, 15],
    getTargetPosition: (d) => [d.x1, d.y1, 15],
    getColor: (d) => [
      250,
      Math.round(204 - 110 * d.norm_flow),
      21,
      Math.round(130 + 125 * d.norm_flow),
    ],
    getWidth: (d) => 3 + d.norm_flow * 9,
    widthUnits: "pixels",
  });
  const pairs = new ArcLayer<SelectLinkOdDto>({
    id: "select-link-od",
    data: link.top_od_pairs,
    ...inMetersFrom(origin),
    getSourcePosition: (d) => [...d.from_xy, 18],
    getTargetPosition: (d) => [...d.to_xy, 18],
    getSourceColor: [250, 204, 21, 215],
    getTargetColor: [34, 211, 238, 225],
    getWidth: 4,
    getHeight: 0.35,
    greatCircle: false,
  });
  const pin = new ScatterplotLayer<[number, number]>({
    id: "select-link-pin",
    data: [link.click_xy],
    ...inMetersFrom(origin),
    getPosition: (d) => [...d, 20],
    getRadius: 42,
    radiusMinPixels: 7,
    radiusMaxPixels: 14,
    getFillColor: [250, 204, 21, 245],
    getLineColor: [255, 255, 255, 255],
    lineWidthMinPixels: 3,
    stroked: true,
  });
  return link.top_od_pairs.length > 0 ? [roads, pairs, pin] : [roads, pin];
}

export function inspectedStopLayer(origin: LonLatAlt, stop: TransitStopDto): Layer {
  return new ScatterplotLayer<TransitStopDto>({
    id: "inspected-stop-ring",
    data: [stop],
    ...inMetersFrom(origin),
    getPosition: (d) => [d.x, d.y, 18],
    getRadius: 70,
    radiusMinPixels: 10,
    radiusMaxPixels: 22,
    getFillColor: [167, 139, 250, 75],
    getLineColor: [255, 255, 255, 255],
    lineWidthMinPixels: 3,
    stroked: true,
  });
}
