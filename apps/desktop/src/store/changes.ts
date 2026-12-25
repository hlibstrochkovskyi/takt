import type { TransitNetworkSnapshotDto } from "../ipc/types";
import type { AppStore } from "./appStore";

/** Something changed that the simulated day depends on. */
export function simInputsChanged(s: AppStore) {
  return { simInputEpoch: s.simInputEpoch + 1, simStale: s.simResult !== null };
}

/** Something changed that the proposals of the optimizer depend on. */
export function optInputsChanged(s: AppStore) {
  return { optInputEpoch: s.optInputEpoch + 1, optStale: s.optResult !== null };
}

export function inputsChanged(s: AppStore) {
  return { ...simInputsChanged(s), ...optInputsChanged(s) };
}

/** The whole network was replaced, not only one of its lines. */
export function replacedNetwork(snapshot: TransitNetworkSnapshotDto) {
  return {
    transitSnapshot: snapshot,
    bikeAccessEnabled: snapshot.bike_access_enabled,
    parkAndRideEnabled: snapshot.park_and_ride_enabled,
    selectedLineId: null,
    selectedLineProfile: null,
    inspectedStop: null,
  };
}
