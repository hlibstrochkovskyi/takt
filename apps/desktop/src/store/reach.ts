import * as api from "../ipc/client";
import type { IsochroneMode } from "../ipc/types";
import type { Slice } from "./appStore";

export interface ReachSlice {
  isochroneMode: IsochroneMode;

  computeIsochroneAt: (lon: number, lat: number, depS?: number) => Promise<void>;
  setIsochroneMode: (mode: IsochroneMode) => Promise<void>;
  setIsochroneDepS: (depS: number) => Promise<void>;
  clearIsochrone: () => void;
}

export const reachSlice: Slice<ReachSlice> = (set, get) => {
  let latest = 0;

  return {
    isochroneMode: "Transit",

    computeIsochroneAt: async (lon, lat, departure) => {
      const { activeCity, isochroneMode: mode, simTimeSec } = get();
      if (!activeCity) return;
      const id = ++latest;
      const outdated = () => id !== latest || get().activeCity !== activeCity;
      const depS = Math.floor(departure ?? simTimeSec);
      // Set before the answer, so that a change of the mode meanwhile keeps the place and time.
      set({ isochroneOriginLonLat: [lon, lat], isochroneDepS: depS });
      try {
        const isochroneResult = await api.computeIsochrone({ lon, lat, depS, mode });
        if (!outdated()) set({ isochroneResult, error: null });
      } catch (err) {
        if (!outdated()) set({ error: String(err) });
      }
    },

    setIsochroneMode: async (isochroneMode) => {
      set({ isochroneMode });
      const { isochroneOriginLonLat: origin, isochroneDepS } = get();
      if (origin) await get().computeIsochroneAt(...origin, isochroneDepS ?? undefined);
    },

    setIsochroneDepS: async (depS) => {
      const { isochroneOriginLonLat: origin } = get();
      if (origin) await get().computeIsochroneAt(...origin, depS);
    },

    clearIsochrone: () => {
      latest++;
      set({ isochroneResult: null, isochroneOriginLonLat: null, isochroneDepS: null });
    },
  };
};
