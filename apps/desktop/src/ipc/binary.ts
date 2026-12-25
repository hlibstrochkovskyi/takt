import type { RoadColorMode } from "./types";

/** Marks a missing trip. */
export const NO_TRIP = 0xffffffff;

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
  tripIds: Uint32Array;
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
  if (version !== 1 && version !== 2) {
    throw new Error(`Unsupported trajectories binary version: ${version}`);
  }

  const numTrips = view.getUint32(8, true);
  const numVertices = view.getUint32(12, true);
  const offsetsOff = view.getUint32(16, true);
  const positionsOff = view.getUint32(20, true);
  const timestampsOff = view.getUint32(24, true);
  const modesOff = view.getUint32(28, true);
  const offsets = new Uint32Array(buffer, offsetsOff, numTrips + 1);
  // Validate monotonic offsets and terminal vertex bound before GPU slicing
  for (let i = 0; i < numTrips; i++) {
    if (offsets[i] > offsets[i + 1] || offsets[i + 1] > numVertices) {
      throw new Error(`Invalid URTR trajectory offset at trip ${i}`);
    }
  }
  const tripIds =
    version >= 2
      ? new Uint32Array(buffer, view.getUint32(32, true), numTrips)
      : new Uint32Array(numTrips).fill(0xffffffff);

  return {
    numTrips,
    numVertices,
    offsets,
    positions: new Float32Array(buffer, positionsOff, numVertices * 2),
    timestamps: new Float32Array(buffer, timestampsOff, numVertices),
    modes: new Uint8Array(buffer, modesOff, numTrips),
    tripIds,
  };
}

export interface SplitTripsBinary {
  surface: DeckBinaryTripsData | null; // Cars + Pedestrians
  transit: DeckBinaryTripsData | null; // Scheduled Metro/Tram/BRT/Bus vehicle capsules
  surfaceTripIds: Uint32Array;
}

/**
 * Splits decoded trajectories into two binary TypedArray batches:
 * - `surface`: luminous cyan cars + emerald pedestrians
 * - `transit`: vivid high-contrast public transit vehicle capsules rendered above traffic!
 */
export function buildDeckTripsBinarySplit(traj: DecodedTrajectories): SplitTripsBinary {
  const { numTrips, offsets, positions, timestamps, modes, tripIds } = traj;
  let surfTrips = 0;
  let surfVerts = 0;
  let ptTrips = 0;
  let ptVerts = 0;

  for (let i = 0; i < numTrips; i++) {
    const count = offsets[i + 1] - offsets[i];
    if (modes[i] === 2) {
      ptTrips++;
      ptVerts += count;
    } else {
      surfTrips++;
      surfVerts += count;
    }
  }

  const surfaceTripIds = new Uint32Array(surfTrips);

  const buildSub = (wantTransit: boolean, nTrips: number, nVerts: number): DeckBinaryTripsData | null => {
    if (nTrips === 0 || nVerts === 0) return null;
    const subOffsets = new Uint32Array(nTrips + 1);
    const subPos = new Float32Array(nVerts * 2);
    const subTs = new Float32Array(nVerts);
    const subCol = new Uint8Array(nVerts * 3);
    let tCursor = 0;
    let vCursor = 0;

    for (let i = 0; i < numTrips; i++) {
      const isPt = modes[i] === 2;
      if (isPt !== wantTransit) continue;
      const start = offsets[i];
      const end = offsets[i + 1];
      const len = end - start;
      if (!wantTransit) {
        surfaceTripIds[tCursor] = tripIds[i];
      }
      subOffsets[tCursor++] = vCursor;

      // Car = luminous ice-cyan (#7dd3fc), Walk = soft emerald (#34d399), Bike = amber-gold (#fbbf24), Transit = bright magenta-violet (#f472b6)
      const r = isPt ? 244 : modes[i] === 0 ? 125 : modes[i] === 3 ? 251 : 52;
      const g = isPt ? 114 : modes[i] === 0 ? 211 : modes[i] === 3 ? 191 : 211;
      const b = isPt ? 255 : modes[i] === 0 ? 252 : modes[i] === 3 ? 36 : 153;

      subPos.set(positions.subarray(start * 2, end * 2), vCursor * 2);
      subTs.set(timestamps.subarray(start, end), vCursor);
      for (let k = 0; k < len; k++) {
        const cOff = (vCursor + k) * 3;
        subCol[cOff] = r;
        subCol[cOff + 1] = g;
        subCol[cOff + 2] = b;
      }
      vCursor += len;
    }
    subOffsets[nTrips] = vCursor;
    return {
      length: nTrips,
      startIndices: subOffsets,
      attributes: {
        getPath: { value: subPos, size: 2 },
        getTimestamps: { value: subTs, size: 1 },
        getColor: { value: subCol, size: 3 },
      },
    };
  };

  return {
    surface: buildSub(false, surfTrips, surfVerts),
    transit: buildSub(true, ptTrips, ptVerts),
    surfaceTripIds,
  };
}

/**
 * Resolves the trajectory buffer slot for `tripId` ONCE (`-1` if not sampled), avoiding per-frame scans.
 */
export function findTrajectorySlot(traj: DecodedTrajectories, tripId: number): number {
  const { numTrips, tripIds } = traj;
  for (let i = 0; i < numTrips; i++) {
    if (tripIds[i] === tripId) return i;
  }
  return -1;
}

/**
 * Samples the interpolated ENU `[x, y]` position of a pre-resolved trajectory `slot` at `timeSec`
 * in O(log V). Returns `null` when `timeSec` is outside the trip's active time window unless `clamp` is true.
 */
export function sampleTrajectorySlotAtTime(
  traj: DecodedTrajectories,
  slot: number,
  timeSec: number,
  clampToEndpoints = false,
): [number, number] | null {
  if (slot < 0 || slot >= traj.numTrips) return null;
  const { offsets, positions, timestamps } = traj;
  const start = offsets[slot];
  const end = offsets[slot + 1];
  if (end - start < 2) return null;
  const t0 = timestamps[start];
  const tLast = timestamps[end - 1];
  if (timeSec < t0) {
    return clampToEndpoints ? [positions[start * 2], positions[start * 2 + 1]] : null;
  }
  if (timeSec > tLast) {
    return clampToEndpoints ? [positions[(end - 1) * 2], positions[(end - 1) * 2 + 1]] : null;
  }
  let lo = start;
  let hi = end - 1;
  while (lo + 1 < hi) {
    const mid = (lo + hi) >> 1;
    if (timestamps[mid] <= timeSec) lo = mid;
    else hi = mid;
  }
  const dt = Math.max(1e-3, timestamps[hi] - timestamps[lo]);
  const f = Math.min(1, Math.max(0, (timeSec - timestamps[lo]) / dt));
  const x = positions[lo * 2] + f * (positions[hi * 2] - positions[lo * 2]);
  const y = positions[lo * 2 + 1] + f * (positions[hi * 2 + 1] - positions[lo * 2 + 1]);
  return [x, y];
}

export function sampleTrajectoryAtTime(
  traj: DecodedTrajectories,
  tripId: number,
  timeSec: number,
): [number, number] | null {
  return sampleTrajectorySlotAtTime(traj, findTrajectorySlot(traj, tripId), timeSec, true);
}

/**
 * Extracts the complete `[x, y, z]` ENU polyline for a pre-resolved trajectory `slot`
 * (called once per inspected agent in `useMemo`, never inside 60 FPS playback!).
 */
export function extractTrajectoryPath(
  traj: DecodedTrajectories,
  slot: number,
  zMeters = 18,
): [number, number, number][] | null {
  if (slot < 0 || slot >= traj.numTrips) return null;
  const start = traj.offsets[slot];
  const end = traj.offsets[slot + 1];
  if (end - start < 2) return null;
  const out: [number, number, number][] = new Array(end - start);
  for (let v = start; v < end; v++) {
    out[v - start] = [traj.positions[v * 2], traj.positions[v * 2 + 1], zMeters];
  }
  return out;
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
    // Crisp high-contrast palette:
    // Car = ice-cyan (#7dd3fc), Walk = emerald (#34d399), Bike = warm amber (#fbbf24), Transit = magenta (#e879f9)
    const r = mode === 0 ? 125 : mode === 1 ? 52 : mode === 3 ? 251 : 232;
    const g = mode === 0 ? 211 : mode === 1 ? 211 : mode === 3 ? 191 : 121;
    const b = mode === 0 ? 252 : mode === 1 ? 153 : mode === 3 ? 36 : 249;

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

function deltaCongestionColor(
  deltaSlow: number,
  isWalkOnly: boolean,
): [number, number, number, number] {
  if (isWalkOnly) return [63, 63, 70, 35];
  // Negative delta = congestion relieved (Emerald Green!)
  if (deltaSlow <= -0.18) return [16, 185, 129, 255];
  if (deltaSlow <= -0.05) return [52, 211, 153, 225];
  // Positive delta = congestion worsened (Crimson Rose!)
  if (deltaSlow >= 0.18) return [244, 63, 94, 255];
  if (deltaSlow >= 0.05) return [251, 113, 133, 225];
  // Unchanged roads recede into dark background so relief corridors glow
  return [63, 63, 70, 52];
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
  baselineLoads?: DecodedEdgeLoads | null,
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
    (mode === "congestion" || mode === "delta") &&
    edgeLoads != null &&
    edgeLoads.numRenderEdges === numEdges &&
    edgeLoads.numBins > 0;
  const hasDelta =
    mode === "delta" &&
    hasLoads &&
    baselineLoads != null &&
    baselineLoads.numRenderEdges === numEdges &&
    baselineLoads.numBins === edgeLoads.numBins;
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
    } else if (hasDelta && baselineLoads) {
      const idx = e * edgeLoads.numBins + clampedBin;
      const delta = (edgeLoads.congestionX1000[idx] - baselineLoads.congestionX1000[idx]) * 0.001;
      rgba = deltaCongestionColor(delta, rc >= 8);
      if (Math.abs(delta) >= 0.05 && rc < 8) {
        width *= 1.55;
      }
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
