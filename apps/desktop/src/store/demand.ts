import * as api from "../ipc/client";
import type { DemandBrushEntry, DemandBrushKind } from "../ipc/types";
import type { Slice } from "./appStore";
import { inputsChanged } from "./changes";

export interface DemandSlice {
  simPopulation: number;
  demandBrushKind: DemandBrushKind;
  demandBrushRadiusM: number;
  demandBrushIntensity: number;

  setSimPopulation: (population: number) => void;
  setDemandBrushKind: (kind: DemandBrushKind) => void;
  setDemandBrushRadiusM: (radius: number) => void;
  setDemandBrushIntensity: (intensity: number) => void;
  placeDemandBrushAt: (lon: number, lat: number) => Promise<void>;
  clearAllDemandBrushes: () => Promise<void>;
}

export const MAX_POPULATION = 2_000_000;

/** Residents of the city including the housing that the user added, and before the limit. */
export function populationWithBrushes(population: number, brushes: DemandBrushEntry[]): number {
  const added = brushes.map((b) => Math.round(Math.max(0, b.brush.added_residents)));
  return added.reduce((sum, residents) => sum + residents, population);
}

export const demandSlice: Slice<DemandSlice> = (set, get) => {
  const setBrushes = async (request: () => Promise<DemandBrushEntry[]>) => {
    const { activeCity } = get();
    if (!activeCity) return;
    try {
      const demandBrushes = await request();
      if (get().activeCity === activeCity) {
        set((s) => ({ demandBrushes, ...inputsChanged(s), error: null }));
      }
    } catch (err) {
      set({ error: String(err) });
    }
  };

  return {
    simPopulation: 60_000,
    demandBrushKind: "residents",
    demandBrushRadiusM: 450,
    demandBrushIntensity: 2,

    setSimPopulation: (simPopulation) => set((s) => ({ simPopulation, ...inputsChanged(s) })),
    setDemandBrushKind: (demandBrushKind) => set({ demandBrushKind }),
    setDemandBrushRadiusM: (demandBrushRadiusM) => set({ demandBrushRadiusM }),
    setDemandBrushIntensity: (demandBrushIntensity) => set({ demandBrushIntensity }),
    placeDemandBrushAt: (lon, lat) =>
      setBrushes(() => {
        const s = get();
        return api.addDemandBrush({
          lon,
          lat,
          radiusM: s.demandBrushRadiusM,
          kind: s.demandBrushKind,
          intensity: s.demandBrushIntensity,
        });
      }),
    clearAllDemandBrushes: () => setBrushes(api.clearDemandBrushes),
  };
};
