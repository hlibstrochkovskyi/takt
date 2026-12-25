import type { Layer } from "@deck.gl/core";
import { TripsLayer } from "@deck.gl/geo-layers";
import { PathLayer, ScatterplotLayer } from "@deck.gl/layers";
import {
  extractTrajectoryPath,
  findTrajectorySlot,
  NO_TRIP,
  sampleTrajectorySlotAtTime,
  type DecodedTrajectories,
  type SplitTripsBinary,
} from "../../ipc/binary";
import { useAppStore } from "../../store/appStore";
import { inMetersFrom, type LonLatAlt, type Rgba } from "./common";

const AT_ONCE = { capRounded: true, jointRounded: true, widthUnits: "meters", fadeTrail: true } as const;

/** Travellers and transit vehicles with their trail at a time of day. */
export function vehicleLayers(
  origin: LonLatAlt,
  trips: SplitTripsBinary,
  timeSec: number,
  pickable: boolean,
): Layer[] {
  const layers: Layer[] = [];
  if (trips.surface) {
    layers.push(
      new TripsLayer({
        id: "sim-agent-trips",
        // deck.gl accepts binary data here, but its types do not say so.
        data: trips.surface as never,
        ...inMetersFrom(origin),
        ...AT_ONCE,
        currentTime: timeSec,
        trailLength: 28,
        getWidth: 3.4,
        widthMinPixels: 2,
        widthMaxPixels: 5,
        opacity: 0.88,
        pickable,
        onClick: ({ index }) => {
          const trip = trips.surfaceTripIds[index] ?? NO_TRIP;
          const { editorTool, inspectAgentByTripId } = useAppStore.getState();
          if (editorTool === "inspect" && trip !== NO_TRIP) void inspectAgentByTripId(trip);
        },
      }),
    );
  }
  if (trips.transit) {
    layers.push(
      new TripsLayer({
        id: "sim-pt-capsules",
        data: trips.transit as never,
        ...inMetersFrom(origin),
        ...AT_ONCE,
        currentTime: timeSec,
        trailLength: 42,
        getWidth: 7.5,
        widthMinPixels: 4.5,
        widthMaxPixels: 10,
        opacity: 0.98,
      }),
    );
  }
  return layers;
}

/** The trip of the inspected traveller. */
export interface FollowedTrip {
  /** Null outside the time of the trip, unless `clamp` keeps it at the ends. */
  positionAt: (timeSec: number, clamp: boolean) => [number, number] | null;
  layersAt: (origin: LonLatAlt, timeSec: number) => Layer[];
}

/** Returns null if the trip is not among those that are drawn. */
export function followedTrip(
  trajectories: DecodedTrajectories,
  tripId: number,
): FollowedTrip | null {
  const slot = findTrajectorySlot(trajectories, tripId);
  const path = extractTrajectoryPath(trajectories, slot, 18);
  if (!path) return null;
  // Both arrays stay the same while the time runs, so that deck.gl does not rebuild the way.
  const way = [{ path }];
  const ends: { position: LonLatAlt; color: Rgba }[] = [
    { position: path[0], color: [52, 211, 153, 255] },
    { position: path[path.length - 1], color: [251, 191, 36, 255] },
  ];
  const positionAt = (timeSec: number, clamp: boolean) =>
    sampleTrajectorySlotAtTime(trajectories, slot, timeSec, clamp);
  return {
    positionAt,
    layersAt: (origin, timeSec) => [
      new PathLayer<{ path: LonLatAlt[] }>({
        id: "inspected-agent-path",
        data: way,
        ...inMetersFrom(origin),
        getPath: (d) => d.path,
        getColor: [56, 189, 248, 225],
        getWidth: 5,
        widthUnits: "pixels",
        capRounded: true,
        jointRounded: true,
      }),
      new ScatterplotLayer<{ position: LonLatAlt; color: Rgba }>({
        id: "inspected-agent-endpoints",
        data: ends,
        ...inMetersFrom(origin),
        getPosition: (d) => [d.position[0], d.position[1], 21],
        getFillColor: (d) => d.color,
        getLineColor: [9, 9, 11, 255],
        getRadius: 24,
        radiusMinPixels: 5,
        radiusMaxPixels: 9,
        lineWidthMinPixels: 2,
        stroked: true,
      }),
      new ScatterplotLayer<[number, number]>({
        id: "inspected-agent-dot",
        data: [positionAt(timeSec, true) ?? [path[0][0], path[0][1]]],
        ...inMetersFrom(origin),
        getPosition: (d) => [d[0], d[1], 24],
        getFillColor: [255, 255, 255, 255],
        getLineColor: [56, 189, 248, 255],
        getRadius: 38,
        radiusMinPixels: 9,
        radiusMaxPixels: 16,
        lineWidthMinPixels: 3.5,
        stroked: true,
      }),
    ],
  };
}
