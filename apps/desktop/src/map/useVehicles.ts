import type { Layer } from "@deck.gl/core";
import { useMemo } from "react";
import { buildDeckTripsBinarySplit } from "../ipc/binary";
import { useStoreFields } from "../store/appStore";
import { followedTrip, vehicleLayers } from "./layers/vehicles";
import { originOf } from "./useMapLayers";

export interface Vehicles {
  layersAt: (timeSec: number) => Layer[];
  /** Longitude and latitude of the inspected traveller. */
  followedAt: (timeSec: number, clamp: boolean) => [number, number] | null;
}

/** Everything on the map that moves with the time of day. */
export function useVehicles(): Vehicles {
  const { activeCity, layers, trajectories, inspectedAgent, editorTool } = useStoreFields(
    "activeCity",
    "layers",
    "trajectories",
    "inspectedAgent",
    "editorTool",
  );
  const visible = layers.agents;
  const canClick = editorTool === "inspect";
  const tripId = inspectedAgent?.selected_trip_id;
  const trips = useMemo(
    () => trajectories && buildDeckTripsBinarySplit(trajectories),
    [trajectories],
  );
  const followed = useMemo(
    () => (trajectories && tripId !== undefined ? followedTrip(trajectories, tripId) : null),
    [trajectories, tripId],
  );

  return useMemo(() => {
    const origin = originOf(activeCity);
    return {
      layersAt: (timeSec) => {
        if (!origin || !trips || !visible) return [];
        return [
          ...vehicleLayers(origin, trips, timeSec, canClick),
          ...(followed?.layersAt(origin, timeSec) ?? []),
        ];
      },
      followedAt: (timeSec, clamp) => {
        const position = followed?.positionAt(timeSec, clamp);
        if (!position || !activeCity) return null;
        const { origin: center, meters_per_deg_lon, meters_per_deg_lat } = activeCity.meta.proj;
        return [
          center.lon + position[0] / meters_per_deg_lon,
          center.lat + position[1] / meters_per_deg_lat,
        ];
      },
    };
  }, [activeCity, trips, followed, visible, canClick]);
}
