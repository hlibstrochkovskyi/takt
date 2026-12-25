import { findTrajectorySlot, NO_TRIP } from "../ipc/binary";
import * as api from "../ipc/client";
import type { TransitStopDto } from "../ipc/types";
import type { AppStore, Slice } from "./appStore";
import { nothingInspected } from "./session";
import { timeOfDay } from "./view";

export interface InspectionSlice {
  selectLineForProfile: (lineId: number | null) => Promise<void>;
  runSelectLinkAt: (lon: number, lat: number) => Promise<void>;
  clearSelectLink: () => void;
  inspectTransitStop: (stop: TransitStopDto | null) => void;
  inspectAgentByTripId: (tripId: number) => Promise<void>;
  selectAgentLeg: (tripId: number, departureS: number) => void;
  clearInspectedAgent: () => void;
  setFollowAgent: (v: boolean) => void;
}

export const inspectionSlice: Slice<InspectionSlice> = (set, get) => {
  let latest = 0;

  /** Asks the backend and shows the answer unless something else was chosen meanwhile. */
  const inspect = async <T>(
    request: () => Promise<T | null>,
    show: (found: T | null) => Partial<AppStore> | null,
  ) => {
    const { activeCity, simResult } = get();
    if (!activeCity) return;
    const id = ++latest;
    const outdated = () =>
      id !== latest || get().activeCity !== activeCity || get().simResult !== simResult;
    try {
      const patch = show(await request());
      if (patch && !outdated()) set({ ...nothingInspected, ...patch, error: null });
    } catch (err) {
      if (!outdated()) set({ error: String(err) });
    }
  };

  return {
    selectLineForProfile: async (lineId) => {
      if (lineId === null) {
        latest++;
        set({ selectedLineId: null, selectedLineProfile: null });
        return;
      }
      await inspect(
        () => api.getLineVerticalProfile(lineId),
        (selectedLineProfile) => ({ selectedLineId: lineId, selectedLineProfile }),
      );
    },

    runSelectLinkAt: async (lon, lat) => {
      if (!get().simResult) return;
      await inspect(
        () => api.selectLinkAnalysis(lon, lat),
        (selectLinkResult) => ({ selectLinkResult }),
      );
    },

    clearSelectLink: () => {
      latest++;
      set({ selectLinkResult: null });
    },

    inspectTransitStop: (stop) => {
      latest++;
      set(stop ? { ...nothingInspected, inspectedStop: stop } : { inspectedStop: null });
    },

    inspectAgentByTripId: async (tripId) => {
      if (tripId === NO_TRIP || !get().simResult) return;
      await inspect(
        () => api.inspectAgent(tripId),
        (inspectedAgent) => inspectedAgent && { inspectedAgent },
      );
    },

    selectAgentLeg: (tripId, departureS) => {
      latest++;
      set((s) => {
        // Only some of the trips are drawn, and the camera cannot follow the others.
        const drawn = s.trajectories !== null && findTrajectorySlot(s.trajectories, tripId) >= 0;
        return {
          simTimeSec: timeOfDay(departureS),
          followAgent: drawn && s.followAgent,
          inspectedAgent: s.inspectedAgent && { ...s.inspectedAgent, selected_trip_id: tripId },
        };
      });
    },

    clearInspectedAgent: () => {
      latest++;
      set({ inspectedAgent: null, followAgent: false });
    },

    setFollowAgent: (followAgent) => set({ followAgent }),
  };
};
