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

export interface DeckBinaryTripsData {
  length: number;
  startIndices: Uint32Array;
  attributes: {
    getPath: { value: Float32Array; size: number };
    getTimestamps: { value: Float32Array; size: number };
    getColor: { value: Uint8Array; size: number };
  };
}

/** Header of a message from the backend: four letters, the version, counts and offsets. */
function readHeader(buffer: ArrayBuffer, magic: string, version: number): (word: number) => number {
  const view = new DataView(buffer);
  const found = String.fromCharCode(...new Uint8Array(buffer, 0, 4));
  if (found !== magic) throw new Error(`Expected ${magic} data but got ${found}`);
  const word = (index: number) => view.getUint32(index * 4, true);
  if (word(1) !== version) throw new Error(`Unknown version ${word(1)} of ${magic} data`);
  return word;
}

export function decodeRoadsBinary(buffer: ArrayBuffer): DecodedRoadBuffers {
  const word = readHeader(buffer, "URDS", 1);
  const numEdges = word(2);
  const numVertices = word(3);
  return {
    numEdges,
    numVertices,
    offsets: new Uint32Array(buffer, word(4), numEdges + 1),
    positions: new Float32Array(buffer, word(5), numVertices * 2),
    roadClasses: new Uint8Array(buffer, word(6), numEdges),
    gradesX10: new Uint16Array(buffer, word(7), numEdges),
    lanes: new Uint8Array(buffer, word(8), numEdges),
  };
}

export function decodeEdgeLoadsBinary(buffer: ArrayBuffer): DecodedEdgeLoads {
  const word = readHeader(buffer, "URTL", 1);
  const numRenderEdges = word(2);
  const numBins = word(3);
  return {
    numRenderEdges,
    numBins,
    congestionX1000: new Uint16Array(buffer, word(4), numRenderEdges * numBins),
  };
}

export function decodeTrajectoriesBinary(buffer: ArrayBuffer): DecodedTrajectories {
  const word = readHeader(buffer, "URTR", 2);
  const numTrips = word(2);
  const numVertices = word(3);
  return {
    numTrips,
    numVertices,
    offsets: new Uint32Array(buffer, word(4), numTrips + 1),
    positions: new Float32Array(buffer, word(5), numVertices * 2),
    timestamps: new Float32Array(buffer, word(6), numVertices),
    modes: new Uint8Array(buffer, word(7), numTrips),
    tripIds: new Uint32Array(buffer, word(8), numTrips),
  };
}

/** Id of drawn vehicles that are not a trip of a traveller. */
export const NO_TRIP = 0xffffffff;

type Rgb = [number, number, number];

/** Values of the `modes` of trajectories. */
const TRANSIT = 2;
const TRIP_COLORS: Record<number, Rgb> = {
  0: [125, 211, 252], // car
  1: [52, 211, 153], // on foot
  2: [244, 114, 255], // transit vehicle
  3: [251, 191, 36], // bicycle
};

export interface SplitTripsBinary {
  /** Travellers by car, by bicycle and on foot. */
  surface: DeckBinaryTripsData | null;
  /** Transit vehicles, which are drawn above the others. */
  transit: DeckBinaryTripsData | null;
  surfaceTripIds: Uint32Array;
}

function packTrips(traj: DecodedTrajectories, trips: number[]): DeckBinaryTripsData | null {
  const { offsets, positions, timestamps, modes } = traj;
  const startIndices = new Uint32Array(trips.length + 1);
  trips.forEach((trip, i) => {
    startIndices[i + 1] = startIndices[i] + offsets[trip + 1] - offsets[trip];
  });
  const vertices = startIndices[trips.length];
  if (vertices === 0) return null;
  const path = new Float32Array(vertices * 2);
  const times = new Float32Array(vertices);
  const colors = new Uint8Array(vertices * 3);
  trips.forEach((trip, i) => {
    const [from, to] = [offsets[trip], offsets[trip + 1]];
    path.set(positions.subarray(from * 2, to * 2), startIndices[i] * 2);
    times.set(timestamps.subarray(from, to), startIndices[i]);
    const color = TRIP_COLORS[modes[trip]] ?? TRIP_COLORS[1];
    for (let v = startIndices[i]; v < startIndices[i + 1]; v++) {
      colors[v * 3] = color[0];
      colors[v * 3 + 1] = color[1];
      colors[v * 3 + 2] = color[2];
    }
  });
  return {
    length: trips.length,
    startIndices,
    attributes: {
      getPath: { value: path, size: 2 },
      getTimestamps: { value: times, size: 1 },
      getColor: { value: colors, size: 3 },
    },
  };
}

export function buildDeckTripsBinarySplit(traj: DecodedTrajectories): SplitTripsBinary {
  const surface: number[] = [];
  const transit: number[] = [];
  for (let trip = 0; trip < traj.numTrips; trip++) {
    (traj.modes[trip] === TRANSIT ? transit : surface).push(trip);
  }
  return {
    surface: packTrips(traj, surface),
    transit: packTrips(traj, transit),
    surfaceTripIds: Uint32Array.from(surface, (trip) => traj.tripIds[trip]),
  };
}

/** Position of a trip in the buffers, or -1 if it is not drawn. */
export function findTrajectorySlot(traj: DecodedTrajectories, tripId: number): number {
  return traj.tripIds.indexOf(tripId);
}

/** Vertices of a drawn trip, or null if it has fewer than two. */
function verticesOf(traj: DecodedTrajectories, slot: number): { first: number; last: number } | null {
  if (slot < 0 || slot >= traj.numTrips) return null;
  const first = traj.offsets[slot];
  const last = traj.offsets[slot + 1] - 1;
  return last > first ? { first, last } : null;
}

/**
 * Where a traveller is at `timeSec`, in metres from the city centre. Before and after the trip
 * the result is null, or its first or last point with `clampToEndpoints`.
 */
export function sampleTrajectorySlotAtTime(
  traj: DecodedTrajectories,
  slot: number,
  timeSec: number,
  clampToEndpoints = false,
): [number, number] | null {
  const vertices = verticesOf(traj, slot);
  if (!vertices) return null;
  const { positions, timestamps } = traj;
  let { first: lo, last: hi } = vertices;
  const outside = timeSec < timestamps[lo] || timeSec > timestamps[hi];
  if (outside && !clampToEndpoints) return null;
  while (lo + 1 < hi) {
    const mid = (lo + hi) >> 1;
    if (timestamps[mid] <= timeSec) lo = mid;
    else hi = mid;
  }
  const duration = Math.max(1e-3, timestamps[hi] - timestamps[lo]);
  const f = Math.min(1, Math.max(0, (timeSec - timestamps[lo]) / duration));
  const between = (axis: number) => {
    const from = positions[lo * 2 + axis];
    return from + f * (positions[hi * 2 + axis] - from);
  };
  return [between(0), between(1)];
}

/** The whole way of a drawn trip at the height `z`. */
export function extractTrajectoryPath(
  traj: DecodedTrajectories,
  slot: number,
  z: number,
): [number, number, number][] | null {
  const vertices = verticesOf(traj, slot);
  if (!vertices) return null;
  const path: [number, number, number][] = [];
  for (let v = vertices.first; v <= vertices.last; v++) {
    path.push([traj.positions[v * 2], traj.positions[v * 2 + 1], z]);
  }
  return path;
}
