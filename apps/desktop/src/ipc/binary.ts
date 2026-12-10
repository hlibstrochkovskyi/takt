import type { RoadColorMode } from "./types";

export interface DecodedRoadBuffers {
  numEdges: number;
  numVertices: number;
  offsets: Uint32Array;
  positions: Float32Array;
  roadClasses: Uint8Array;
  gradesX10: Uint16Array;
  lanes: Uint8Array;
}

export interface DecodedEdgeLoads {
  numRenderEdges: number;
  numBins: number;
  congestionX1000: Uint16Array;
}

export interface DecodedTrajectories {
  numTrips: number;
  numVertices: number;
  offsets: Uint32Array;
  positions: Float32Array;
  timestamps: Float32Array;
  modes: Uint8Array;
}

export interface DeckBinaryPathData {
  length: number;
  startIndices: Uint32Array;
  attributes: {
    getPath: { value: Float32Array; size: number };
    getColor: { value: Uint8Array; size: number };
    getWidth: { value: Float32Array; size: number };
  };
}

export interface DeckBinaryTripsData {
  length: number;
  startIndices: Uint32Array;
  attributes: {
    getPath: { value: Float32Array; size: number };
    getTimestamps: { value: Float32Array; size: number };
    getColor: { value: Uint8Array; size: number };
  };
}

function readMagic(view: DataView): string {
  return (
    String.fromCharCode(view.getUint8(0)) +
    String.fromCharCode(view.getUint8(1)) +
    String.fromCharCode(view.getUint8(2)) +
    String.fromCharCode(view.getUint8(3))
  );
}

/**
 * Zero-copy decoder for the 4-byte-aligned `URDS` binary road payload.
 */
export function decodeRoadsBinary(buffer: ArrayBuffer): DecodedRoadBuffers {
  const view = new DataView(buffer);
  const magic = readMagic(view);
  if (magic !== "URDS") {
    throw new Error(`Invalid roads binary magic: ${magic}`);
  }
  const version = view.getUint32(4, true);
  if (version !== 1) {
    throw new Error(`Unsupported roads binary version: ${version}`);
  }

  const numEdges = view.getUint32(8, true);
  const numVertices = view.getUint32(12, true);
  const offsetsOff = view.getUint32(16, true);
  const positionsOff = view.getUint32(20, true);
  const roadClassOff = view.getUint32(24, true);
  const gradeX10Off = view.getUint32(28, true);
  const lanesOff = view.getUint32(32, true);

  return {
    numEdges,
    numVertices,
    offsets: new Uint32Array(buffer, offsetsOff, numEdges + 1),
    positions: new Float32Array(buffer, positionsOff, numVertices * 2),
    roadClasses: new Uint8Array(buffer, roadClassOff, numEdges),
    gradesX10: new Uint16Array(buffer, gradeX10Off, numEdges),
    lanes: new Uint8Array(buffer, lanesOff, numEdges),
  };
}

/**
 * Zero-copy decoder for the 4-byte-aligned `URTL` binary edge congestion matrix.
 */
export function decodeEdgeLoadsBinary(buffer: ArrayBuffer): DecodedEdgeLoads {
  const view = new DataView(buffer);
  const magic = readMagic(view);
  if (magic !== "URTL") {
    throw new Error(`Invalid edge loads binary magic: ${magic}`);
  }
  const version = view.getUint32(4, true);
  if (version !== 1) {
    throw new Error(`Unsupported edge loads binary version: ${version}`);
  }
  const numRenderEdges = view.getUint32(8, true);
  const numBins = view.getUint32(12, true);
  const dataOff = view.getUint32(16, true);

  return {
    numRenderEdges,
    numBins,
    congestionX1000: new Uint16Array(buffer, dataOff, numRenderEdges * numBins),
  };
}

/**
 * Zero-copy decoder for the 4-byte-aligned `URTR` binary trajectory payload.
 */
export function decodeTrajectoriesBinary(buffer: ArrayBuffer): DecodedTrajectories {
  const view = new DataView(buffer);
  const magic = readMagic(view);
  if (magic !== "URTR") {
    throw new Error(`Invalid trajectories binary magic: ${magic}`);
  }
  const version = view.getUint32(4, true);
  if (version !== 1) {
    throw new Error(`Unsupported trajectories binary version: ${version}`);
  }

  const numTrips = view.getUint32(8, true);
  const numVertices = view.getUint32(12, true);
  const offsetsOff = view.getUint32(16, true);
  const positionsOff = view.getUint32(20, true);
  const timestampsOff = view.getUint32(24, true);
  const modesOff = view.getUint32(28, true);

  return {
    numTrips,
    numVertices,
    offsets: new Uint32Array(buffer, offsetsOff, numTrips + 1),
    positions: new Float32Array(buffer, positionsOff, numVertices * 2),
    timestamps: new Float32Array(buffer, timestampsOff, numVertices),
    modes: new Uint8Array(buffer, modesOff, numTrips),
  };
}

/**
 * Packs decoded trajectories into binary vertex-aligned TypedArrays for `deck.gl` `TripsLayer`.
 */
export function buildDeckTripsBinary(traj: DecodedTrajectories): DeckBinaryTripsData {
  const { numTrips, numVertices, offsets, positions, timestamps, modes } = traj;
  const colors = new Uint8Array(numVertices * 3);

  for (let i = 0; i < numTrips; i++) {
    const start = offsets[i];
    const end = offsets[i + 1];
    const mode = modes[i];
    // Crisp high-contrast palette that never collides with yellow Primary Roads or Traffic:Slow:
    // Car = luminous ice-cyan (#7dd3fc), Walk = soft emerald (#34d399), Transit = vivid magenta (#e879f9)
    const r = mode === 0 ? 125 : mode === 1 ? 52 : 232;
    const g = mode === 0 ? 211 : mode === 1 ? 211 : 121;
    const b = mode === 0 ? 252 : mode === 1 ? 153 : 249;

    for (let v = start; v < end; v++) {
      const cOff = v * 3;
      colors[cOff] = r;
      colors[cOff + 1] = g;
      colors[cOff + 2] = b;
    }
  }

  return {
    length: numTrips,
    startIndices: offsets,
    attributes: {
      getPath: { value: positions, size: 2 },
      getTimestamps: { value: timestamps, size: 1 },
      getColor: { value: colors, size: 3 },
    },
  };
}

const ROAD_CLASS_COLORS: ReadonlyArray<[number, number, number, number]> = [
  [244, 114, 182, 235], // 0: Motorway
  [251, 146, 60, 230],  // 1: Trunk
  [250, 204, 21, 225],  // 2: Primary
  [56, 189, 248, 210],  // 3: Secondary
  [129, 140, 248, 185], // 4: Tertiary
  [113, 113, 122, 130], // 5: Residential
  [82, 82, 91, 110],    // 6: LivingStreet
  [63, 63, 70, 95],     // 7: Service
  [52, 211, 153, 85],   // 8: Footway
  [16, 185, 129, 100],  // 9: Steps
  [74, 222, 128, 70],   // 10: Track
];

const ROAD_CLASS_WIDTHS: ReadonlyArray<number> = [
  8.0, 6.5, 5.2, 4.0, 3.0, 2.0, 1.6, 1.4, 1.1, 1.1, 1.1,
];

function gradeColor(gradePct: number): [number, number, number, number] {
  if (gradePct < 2.0) return [56, 189, 248, 165];
  if (gradePct < 4.0) return [52, 211, 153, 195];
  if (gradePct < 6.0) return [250, 204, 21, 220];
  if (gradePct < 8.0) return [251, 146, 60, 240];
  return [244, 63, 94, 255];
}

function congestionColor(slowRatio: number, isWalkOnly: boolean): [number, number, number, number] {
  if (isWalkOnly) return [63, 63, 70, 45];
  if (slowRatio < 0.08) return [45, 212, 191, 80];  // Subtle free flow so bottlenecks pop clearly
  if (slowRatio < 0.25) return [163, 230, 53, 185]; // Light traffic
  if (slowRatio < 0.45) return [250, 204, 21, 230]; // Moderate
  if (slowRatio < 0.65) return [251, 146, 60, 248]; // Heavy
  return [244, 63, 94, 255];                        // Gridlock
}

export interface RoadColorWidthBuffers {
  numVertices: number;
  colors: Uint8Array;
  widths: Float32Array;
}

/**
 * Expands per-edge attributes into flat vertex-aligned TypedArrays for deck.gl's
 * binary PathLayer without creating per-edge JS objects.
 * Pass a ping-pong `reuse` pair to eliminate heap allocations during 15-min scrubbing.
 */
export function buildDeckPathBinary(
  roads: DecodedRoadBuffers,
  mode: RoadColorMode,
  edgeLoads?: DecodedEdgeLoads | null,
  timeBin = 32,
  reuse?: RoadColorWidthBuffers | null,
): DeckBinaryPathData {
  const { numEdges, numVertices, offsets, positions, roadClasses, gradesX10 } = roads;
  const canReuse =
    reuse != null &&
    reuse.numVertices === numVertices &&
    reuse.colors.length === numVertices * 4 &&
    reuse.widths.length === numVertices;
  const colors = canReuse ? reuse.colors : new Uint8Array(numVertices * 4);
  const widths = canReuse ? reuse.widths : new Float32Array(numVertices);

  const hasLoads =
    mode === "congestion" &&
    edgeLoads != null &&
    edgeLoads.numRenderEdges === numEdges &&
    edgeLoads.numBins > 0;
  const clampedBin = hasLoads
    ? Math.max(0, Math.min(edgeLoads.numBins - 1, timeBin))
    : 0;

  for (let e = 0; e < numEdges; e++) {
    const start = offsets[e];
    const end = offsets[e + 1];
    const rc = roadClasses[e] < ROAD_CLASS_COLORS.length ? roadClasses[e] : 5;
    let width = ROAD_CLASS_WIDTHS[rc] ?? 2.0;

    let rgba: [number, number, number, number];
    if (mode === "grade") {
      rgba = gradeColor(gradesX10[e] * 0.1);
    } else if (hasLoads) {
      const slow = edgeLoads.congestionX1000[e * edgeLoads.numBins + clampedBin] * 0.001;
      rgba = congestionColor(slow, rc >= 8);
      if (slow > 0.30 && rc < 8) {
        width *= 1.45;
      }
    } else {
      rgba = ROAD_CLASS_COLORS[rc];
    }

    const r = rgba[0];
    const g = rgba[1];
    const b = rgba[2];
    const a = rgba[3];

    for (let v = start; v < end; v++) {
      const cOff = v * 4;
      colors[cOff] = r;
      colors[cOff + 1] = g;
      colors[cOff + 2] = b;
      colors[cOff + 3] = a;
      widths[v] = width;
    }
  }

  return {
    length: numEdges,
    startIndices: offsets,
    attributes: {
      getPath: { value: positions, size: 2 },
      getColor: { value: colors, size: 4 },
      getWidth: { value: widths, size: 1 },
    },
  };
}
