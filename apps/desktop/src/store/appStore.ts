import { create, type StateCreator } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { citySlice, type CitySlice } from "./cities";
import { demandSlice, type DemandSlice } from "./demand";
import { inspectionSlice, type InspectionSlice } from "./inspection";
import { networkSlice, type NetworkSlice } from "./network";
import { optimizerSlice, type OptimizerSlice } from "./optimizer";
import { reachSlice, type ReachSlice } from "./reach";
import { scenarioSlice, type ScenarioSlice } from "./scenario";
import { emptySession, type Session } from "./session";
import { simulationSlice, type SimulationSlice } from "./simulation";
import { viewSlice, type ViewSlice } from "./view";

export type AppStore = Session &
  CitySlice &
  DemandSlice &
  InspectionSlice &
  NetworkSlice &
  OptimizerSlice &
  ReachSlice &
  ScenarioSlice &
  SimulationSlice &
  ViewSlice;

export type Slice<T> = StateCreator<AppStore, [], [], T>;

export const useAppStore = create<AppStore>((...args) => ({
  ...emptySession,
  ...citySlice(...args),
  ...demandSlice(...args),
  ...inspectionSlice(...args),
  ...networkSlice(...args),
  ...optimizerSlice(...args),
  ...reachSlice(...args),
  ...scenarioSlice(...args),
  ...simulationSlice(...args),
  ...viewSlice(...args),
}));

/** Reads several fields. The component renders again only when one of them changes. */
export function useStoreFields<K extends keyof AppStore>(...keys: K[]): Pick<AppStore, K> {
  return useAppStore(
    useShallow((s) => Object.fromEntries(keys.map((key) => [key, s[key]])) as Pick<AppStore, K>),
  );
}
