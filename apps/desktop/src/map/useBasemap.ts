import type { Map as MapLibre } from "maplibre-gl";
import { useEffect, type RefObject } from "react";
import { useAppStore } from "../store/appStore";

const OPACITIES: { layer: string; property: string; usual: number; xray: number }[] = [
  { layer: "buildings-3d", property: "fill-extrusion-opacity", usual: 0.82, xray: 0.14 },
  { layer: "landuse-urban", property: "fill-opacity", usual: 0.6, xray: 0.12 },
  { layer: "landuse-park", property: "fill-opacity", usual: 0.75, xray: 0.15 },
  { layer: "basemap-roads", property: "line-opacity", usual: 0.65, xray: 0.18 },
  { layer: "label-places", property: "text-opacity", usual: 0.75, xray: 0.2 },
  { layer: "label-streets", property: "text-opacity", usual: 0.75, xray: 0.2 },
  { layer: "label-water", property: "text-opacity", usual: 0.75, xray: 0.2 },
];

function easeInOut(t: number): number {
  return t < 0.5 ? 4 * t ** 3 : 1 - (2 - 2 * t) ** 3 / 2;
}

/** Shows or hides the buildings, fades the map for x-ray and flies to chosen places. */
export function useBasemap(map: RefObject<MapLibre | null>) {
  const showBuildings = useAppStore((s) => s.layers.buildings3d);
  const xray = useAppStore((s) => s.layers.xray);
  const target = useAppStore((s) => s.cameraJumpTarget);

  useEffect(() => {
    const current = map.current;
    if (!current) return;
    const apply = () => {
      const visibility = showBuildings ? "visible" : "none";
      current.setLayoutProperty("buildings-3d", "visibility", visibility);
      for (const o of OPACITIES) {
        current.setPaintProperty(o.layer, o.property, xray ? o.xray : o.usual);
      }
    };
    if (current.isStyleLoaded()) {
      apply();
      return;
    }
    current.once("load", apply);
    return () => {
      current.off("load", apply);
    };
  }, [map, showBuildings, xray]);

  useEffect(() => {
    if (!map.current || !target) return;
    map.current.stop();
    const { lon, lat, zoom, smooth } = target;
    const flight = smooth
      ? { curve: 1.45, speed: 1.05, minZoom: 3, maxDuration: 2600 }
      : { duration: 950 };
    map.current.flyTo({ center: [lon, lat], zoom, ...flight, essential: true, easing: easeInOut });
  }, [map, target]);
}
