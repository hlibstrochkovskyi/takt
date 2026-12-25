import { COORDINATE_SYSTEM, type PickingInfo } from "@deck.gl/core";
import { useAppStore } from "../../store/appStore";
import type { HoveredEntity } from "../../store/view";

export type LonLatAlt = [number, number, number];
export type Rgb = [number, number, number];
export type Rgba = [number, number, number, number];

/** For layers whose data is in metres from the city centre. */
export function inMetersFrom(origin: LonLatAlt) {
  return { coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS, coordinateOrigin: origin };
}

/** Shows a text next to the pointer while it is above an object. */
export function tooltip<T>(describe: (object: T) => Omit<HoveredEntity, "x" | "y">) {
  return ({ object, x, y }: PickingInfo<T>) =>
    useAppStore.getState().setHoveredEntity(object ? { ...describe(object), x, y } : null);
}
