import type { Map as MapLibre, MapMouseEvent } from "maplibre-gl";
import { useEffect, useRef, useState, type RefObject } from "react";
import { isTauriRuntime, sampleElevation } from "../ipc/client";
import type { BBox, LonLat } from "../ipc/types";
import { useAppStore } from "../store/appStore";

/** Time between two requests for the elevation under the pointer. */
const ELEVATION_INTERVAL_MS = 80;
/** Smaller boxes are accidental clicks. In degrees. */
const MIN_BOX = 1e-4;

function boxBetween(a: LonLat, b: LonLat): BBox | null {
  const box = {
    min_lon: Math.min(a.lon, b.lon),
    min_lat: Math.min(a.lat, b.lat),
    max_lon: Math.max(a.lon, b.lon),
    max_lat: Math.max(a.lat, b.lat),
  };
  const isBig = box.max_lon - box.min_lon > MIN_BOX && box.max_lat - box.min_lat > MIN_BOX;
  return isBig ? box : null;
}

function applyTool({ lon, lat }: LonLat) {
  const s = useAppStore.getState();
  if (s.selectionMode || !s.activeCity) return;
  if (s.editorTool.startsWith("draw_")) s.addDraftWaypoint(lon, lat);
  else if (s.editorTool === "place_depot") void s.placeDepotAt(lon, lat);
  else if (s.editorTool === "brush_demand") void s.placeDemandBrushAt(lon, lat);
  else if (s.editorTool === "isochrone") void s.computeIsochroneAt(lon, lat);
}

/**
 * Selecting an area by dragging, the editing tools and the elevation under the pointer.
 * Returns where the pointer is while the user draws a line.
 */
export function usePointerTools(map: RefObject<MapLibre | null>): [number, number] | null {
  const [pointer, setPointer] = useState<[number, number] | null>(null);
  const dragStart = useRef<LonLat | null>(null);
  const lastElevation = useRef(0);
  const selectionMode = useAppStore((s) => s.selectionMode);
  const editorTool = useAppStore((s) => s.editorTool);

  useEffect(() => {
    if (!map.current) return;
    if (selectionMode) {
      map.current.dragPan.disable();
    } else {
      map.current.dragPan.enable();
      dragStart.current = null;
      useAppStore.getState().setDraftBbox(null);
    }
    const isInspecting = !selectionMode && editorTool === "inspect";
    map.current.getCanvas().style.cursor = isInspecting ? "" : "crosshair";
  }, [map, selectionMode, editorTool]);

  useEffect(() => {
    const target = map.current;
    if (!target) return;
    const position = (ev: MapMouseEvent) => ({ lon: ev.lngLat.lng, lat: ev.lngLat.lat });

    const showElevation = async ({ lon, lat }: LonLat) => {
      const now = performance.now();
      if (now - lastElevation.current < ELEVATION_INTERVAL_MS) return;
      lastElevation.current = now;
      const sample = await sampleElevation(lon, lat);
      if (sample) useAppStore.getState().setHoverInfo({ ...sample, lon, lat });
    };
    const onClick = (ev: MapMouseEvent) => applyTool(position(ev));
    const onMouseDown = (ev: MapMouseEvent) => {
      if (useAppStore.getState().selectionMode) dragStart.current = position(ev);
    };
    const onMouseMove = (ev: MapMouseEvent) => {
      const s = useAppStore.getState();
      const at = position(ev);
      if (s.selectionMode && dragStart.current) {
        const box = boxBetween(dragStart.current, at);
        if (box) s.setDraftBbox(box);
        return;
      }
      setPointer(s.editorTool.startsWith("draw_") ? [at.lon, at.lat] : null);
      if (s.activeCity && isTauriRuntime()) void showElevation(at);
    };
    const onMouseUp = (ev: MapMouseEvent) => {
      const s = useAppStore.getState();
      if (!s.selectionMode || !dragStart.current) return;
      const box = boxBetween(dragStart.current, position(ev));
      dragStart.current = null;
      s.setDraftBbox(null);
      if (box) {
        s.setSelectedBbox(box);
        s.setSelectionMode(false);
      }
    };

    target.on("click", onClick);
    target.on("mousedown", onMouseDown);
    target.on("mousemove", onMouseMove);
    target.on("mouseup", onMouseUp);
    return () => {
      target.off("click", onClick);
      target.off("mousedown", onMouseDown);
      target.off("mousemove", onMouseMove);
      target.off("mouseup", onMouseUp);
    };
  }, [map]);

  return pointer;
}
