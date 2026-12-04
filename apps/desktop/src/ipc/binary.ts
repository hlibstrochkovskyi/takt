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

export interface DeckBinaryPathData {
  length: number;
  startIndices: Uint32Array;
  attributes: {
    getPath: { value: Float32Array; size: number };
    getColor: { value: Uint8Array; size: number };
    getWidth: { value: Float32Array; size: number };
  };
}

/**
 * Zero-copy decoder for the 4-byte-aligned `URDS` binary road payload sent via Tauri IPC.
 */
export function decodeRoadsBinary(buffer: ArrayBuffer): DecodedRoadBuffers {
  const view = new DataView(buffer);
  const magic =
    String.fromCharCode(view.getUint8(0)) +
    String.fromCharCode(view.getUint8(1)) +
    String.fromCharCode(view.getUint8(2)) +
    String.fromCharCode(view.getUint8(3));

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

// RGBA palettes indexed by RoadClass enum (0..10)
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
  8.0, // Motorway
  6.5, // Trunk
  5.2, // Primary
  4.0, // Secondary
  3.0, // Tertiary
  2.0, // Residential
  1.6, // LivingStreet
  1.4, // Service
  1.1, // Footway
  1.1, // Steps
  1.1, // Track
];

function gradeColor(gradePct: number): [number, number, number, number] {
  if (gradePct < 2.0) return [56, 189, 248, 165];   // Flat: cool blue
  if (gradePct < 4.0) return [52, 211, 153, 195];   // Metro-safe (<=4%): emerald
  if (gradePct < 6.0) return [250, 204, 21, 220];   // Tram-safe (4-6%): amber
  if (gradePct < 8.0) return [251, 146, 60, 240];   // Steep tram limit (6-8%): orange
  return [244, 63, 94, 255];                        // Too steep (>8%): crimson
}

/**
 * Expands per-edge attributes into flat vertex-aligned TypedArrays for deck.gl's
 * binary PathLayer without creating per-edge JS objects.
 */
export function buildDeckPathBinary(
  roads: DecodedRoadBuffers,
  mode: RoadColorMode,
): DeckBinaryPathData {
  const { numEdges, numVertices, offsets, positions, roadClasses, gradesX10 } = roads;
  const colors = new Uint8Array(numVertices * 4);
  const widths = new Float32Array(numVertices);

  for (let e = 0; e < numEdges; e++) {
    const start = offsets[e];
    const end = offsets[e + 1];
    const rc = roadClasses[e] < ROAD_CLASS_COLORS.length ? roadClasses[e] : 5;
    const width = ROAD_CLASS_WIDTHS[rc] ?? 2.0;

    let rgba: [number, number, number, number];
    if (mode === "grade") {
      const gradePct = gradesX10[e] * 0.1;
      rgba = gradeColor(gradePct);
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
