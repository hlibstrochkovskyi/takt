import type { DecodedEdgeLoads, DecodedRoadBuffers } from "../ipc/binary";
import type { RoadColorMode } from "../ipc/types";

type Rgba = [number, number, number, number];

interface Step {
  /** The colour applies to values below this one. */
  below: number;
  color: Rgba;
}

/** First class of ways that are closed to cars. */
const FOOTWAY = 8;
/** Used for unknown classes. */
const RESIDENTIAL = 5;

const CLASSES: { color: Rgba; width: number }[] = [
  { color: [244, 114, 182, 235], width: 8 }, // motorway
  { color: [251, 146, 60, 230], width: 6.5 }, // trunk
  { color: [250, 204, 21, 225], width: 5.2 }, // primary
  { color: [56, 189, 248, 210], width: 4 }, // secondary
  { color: [129, 140, 248, 185], width: 3 }, // tertiary
  { color: [113, 113, 122, 130], width: 2 }, // residential
  { color: [82, 82, 91, 110], width: 1.6 }, // living street
  { color: [63, 63, 70, 95], width: 1.4 }, // service
  { color: [52, 211, 153, 85], width: 1.1 }, // footway
  { color: [16, 185, 129, 100], width: 1.1 }, // steps
  { color: [74, 222, 128, 70], width: 1.1 }, // track
];

/** Steepness in percent. */
const GRADE_STEPS: Step[] = [
  { below: 2, color: [56, 189, 248, 165] },
  { below: 4, color: [52, 211, 153, 195] },
  { below: 6, color: [250, 204, 21, 220] },
  { below: 8, color: [251, 146, 60, 240] },
  { below: Infinity, color: [244, 63, 94, 255] },
];

/** Share of the free speed that is lost. */
const CONGESTION_STEPS: Step[] = [
  { below: 0.08, color: [45, 212, 191, 80] },
  { below: 0.25, color: [163, 230, 53, 185] },
  { below: 0.45, color: [250, 204, 21, 230] },
  { below: 0.65, color: [251, 146, 60, 248] },
  { below: Infinity, color: [244, 63, 94, 255] },
];

/** Change of that share compared with the baseline. */
const CHANGE_STEPS: Step[] = [
  { below: -0.18, color: [16, 185, 129, 255] },
  { below: -0.05, color: [52, 211, 153, 225] },
  { below: 0.05, color: [63, 63, 70, 52] },
  { below: 0.18, color: [251, 113, 133, 225] },
  { below: Infinity, color: [244, 63, 94, 255] },
];

const FOOTWAY_WITH_TRAFFIC: Rgba = [63, 63, 70, 45];
const FOOTWAY_WITH_CHANGES: Rgba = [63, 63, 70, 35];

const css = ([r, g, b]: Rgba) => `rgb(${r}, ${g}, ${b})`;
const legend = (steps: Step[], labels: string[]) =>
  labels.map((label, i) => ({ label, color: css(steps[i].color) }));

/** What the colours of the roads mean. */
export const ROAD_LEGENDS: Record<RoadColorMode, { label: string; color: string }[]> = {
  roadClass: ["Motorway", "Trunk", "Primary", "Secondary"].map((label, i) => ({
    label,
    color: css(CLASSES[i].color),
  })),
  grade: legend(GRADE_STEPS, ["<2%", "2–4%", "4–6%", "6–8%", ">8%"]),
  congestion: legend(CONGESTION_STEPS, ["Free", "Light", "Slow", "Heavy", "Jam"]),
  delta: legend(CHANGE_STEPS, ["Much better", "Better", "Same", "Worse", "Much worse"]),
};

function colorOf(steps: Step[], value: number): Rgba {
  return (steps.find((step) => value < step.below) ?? steps[steps.length - 1]).color;
}

/** Colour and width of all roads in the form that the PathLayer of deck.gl reads directly. */
export interface RoadPaths {
  length: number;
  startIndices: Uint32Array;
  attributes: {
    getPath: { value: Float32Array; size: number };
    getColor: { value: Uint8Array; size: number };
    getWidth: { value: Float32Array; size: number };
  };
}

export function buildRoadPaths(
  roads: DecodedRoadBuffers,
  mode: RoadColorMode,
  loads: DecodedEdgeLoads | null,
  baseline: DecodedEdgeLoads | null,
  timeBin: number,
): RoadPaths {
  const { numEdges, numVertices, offsets } = roads;
  const styleOf = roadStyle(roads, mode, loads, baseline, timeBin);
  const colors = new Uint8Array(numVertices * 4);
  const widths = new Float32Array(numVertices);
  for (let edge = 0; edge < numEdges; edge++) {
    const { color, width } = styleOf(edge);
    for (let v = offsets[edge]; v < offsets[edge + 1]; v++) {
      colors[v * 4] = color[0];
      colors[v * 4 + 1] = color[1];
      colors[v * 4 + 2] = color[2];
      colors[v * 4 + 3] = color[3];
      widths[v] = width;
    }
  }
  return {
    length: numEdges,
    startIndices: offsets,
    attributes: {
      getPath: { value: roads.positions, size: 2 },
      getColor: { value: colors, size: 4 },
      getWidth: { value: widths, size: 1 },
    },
  };
}

function roadStyle(
  roads: DecodedRoadBuffers,
  mode: RoadColorMode,
  loads: DecodedEdgeLoads | null,
  baseline: DecodedEdgeLoads | null,
  timeBin: number,
): (edge: number) => { color: Rgba; width: number } {
  const classOf = (edge: number) =>
    roads.roadClasses[edge] < CLASSES.length ? roads.roadClasses[edge] : RESIDENTIAL;
  const widthOf = (edge: number) => CLASSES[classOf(edge)].width;
  if (mode === "grade") {
    return (edge) => ({
      color: colorOf(GRADE_STEPS, roads.gradesX10[edge] / 10),
      width: widthOf(edge),
    });
  }
  if (mode === "roadClass" || !loads || loads.numRenderEdges !== roads.numEdges) {
    return (edge) => CLASSES[classOf(edge)];
  }

  const bin = Math.max(0, Math.min(loads.numBins - 1, timeBin));
  const lossOf = (of: DecodedEdgeLoads, edge: number) =>
    of.congestionX1000[edge * of.numBins + bin] / 1000;
  const comparable =
    baseline?.numRenderEdges === loads.numRenderEdges && baseline.numBins === loads.numBins;
  if (mode === "delta" && baseline && comparable) {
    return (edge) => {
      if (classOf(edge) >= FOOTWAY) return { color: FOOTWAY_WITH_CHANGES, width: widthOf(edge) };
      const change = lossOf(loads, edge) - lossOf(baseline, edge);
      const wide = Math.abs(change) >= 0.05 ? 1.55 : 1;
      return { color: colorOf(CHANGE_STEPS, change), width: widthOf(edge) * wide };
    };
  }
  return (edge) => {
    if (classOf(edge) >= FOOTWAY) return { color: FOOTWAY_WITH_TRAFFIC, width: widthOf(edge) };
    const loss = lossOf(loads, edge);
    const wide = loss > 0.3 ? 1.45 : 1;
    return { color: colorOf(CONGESTION_STEPS, loss), width: widthOf(edge) * wide };
  };
}
