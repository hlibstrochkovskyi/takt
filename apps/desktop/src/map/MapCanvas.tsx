import { MapView, type PickingInfo } from "@deck.gl/core";
import { MapboxOverlay } from "@deck.gl/mapbox";
import maplibregl from "maplibre-gl";
import { useCallback, useEffect, useRef } from "react";
import { useAppStore } from "../store/appStore";
import { buildDarkUrbanStyle } from "./mapStyle";
import { useBasemap } from "./useBasemap";
import { useMapLayers } from "./useMapLayers";
import { usePlayback } from "./usePlayback";
import { usePointerTools } from "./usePointerTools";
import { useVehicles } from "./useVehicles";

/** A click on the map itself, or on the towers above it, asks for the road at that place. */
function onMapClick({ picked, layer, coordinate }: PickingInfo) {
  if (picked && layer?.id !== "h3-demand-hexes") return;
  const { selectionMode, editorTool, runSelectLinkAt } = useAppStore.getState();
  if (selectionMode || editorTool !== "inspect" || !coordinate) return;
  void runSelectLinkAt(coordinate[0], coordinate[1]);
}

function createMap(container: HTMLDivElement) {
  const { mapCenter, setMapCenter, setFollowAgent } = useAppStore.getState();
  const map = new maplibregl.Map({
    container,
    style: buildDarkUrbanStyle(),
    center: [mapCenter.lon, mapCenter.lat],
    zoom: 12.6,
    pitch: 46,
    bearing: -15,
    maxPitch: 75,
  });
  const overlay = new MapboxOverlay({
    interleaved: false,
    // Tunnels lie far below the map and would be cut off when zoomed in. The types of deck.gl
    // do not know that the overlay accepts a view with this id.
    views: new MapView({ id: "mapbox", farZMultiplier: 2.5 }) as never,
    layers: [],
    onClick: onMapClick,
  });
  map.addControl(overlay as unknown as maplibregl.IControl);
  map.addControl(new maplibregl.NavigationControl({ visualizePitch: true }), "bottom-right");
  map.on("moveend", () => {
    if (useAppStore.getState().followAgent) return;
    const { lng, lat } = map.getCenter();
    setMapCenter(lng, lat);
  });
  map.on("dragstart", () => setFollowAgent(false));
  return { map, overlay };
}

export function MapCanvas() {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<maplibregl.Map | null>(null);
  const overlayRef = useRef<MapboxOverlay | null>(null);

  useEffect(() => {
    if (!containerRef.current) return;
    const { map, overlay } = createMap(containerRef.current);
    mapRef.current = map;
    overlayRef.current = overlay;
    return () => {
      overlay.finalize();
      map.remove();
      mapRef.current = null;
      overlayRef.current = null;
    };
  }, []);

  useBasemap(mapRef);
  const pointer = usePointerTools(mapRef);
  const { below, above } = useMapLayers(pointer);
  const vehicles = useVehicles();
  const followAgent = useAppStore((s) => s.followAgent);

  const draw = useCallback(
    (timeSec: number, isPlaying: boolean) => {
      overlayRef.current?.setProps({
        layers: [...below, ...vehicles.layersAt(timeSec), ...above],
      });
      // During playback the camera stays where the trip ended.
      const center = followAgent ? vehicles.followedAt(timeSec, !isPlaying) : null;
      if (center) mapRef.current?.easeTo({ center, duration: 0, animate: false });
    },
    [below, above, vehicles, followAgent],
  );
  usePlayback(draw);

  return <div ref={containerRef} className="w-full h-full" />;
}
