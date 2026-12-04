import { COORDINATE_SYSTEM, type Layer } from "@deck.gl/core";
import { PathLayer, PolygonLayer, ScatterplotLayer } from "@deck.gl/layers";
import { MapboxOverlay } from "@deck.gl/mapbox";
import maplibregl from "maplibre-gl";
import { useEffect, useMemo, useRef, useState } from "react";
import { buildDeckPathBinary } from "../ipc/binary";
import { sampleElevation } from "../ipc/client";
import type { BBox } from "../ipc/types";
import { useAppStore } from "../store/appStore";
import { buildDarkUrbanStyle } from "./mapStyle";

export function MapCanvas() {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<maplibregl.Map | null>(null);
  const overlayRef = useRef<MapboxOverlay | null>(null);
  const dragStartRef = useRef<{ lon: number; lat: number } | null>(null);
  const lastSampleTsRef = useRef<number>(0);

  const [draftBbox, setDraftBbox] = useState<BBox | null>(null);

  const activeCity = useAppStore((s) => s.activeCity);
  const roadBuffers = useAppStore((s) => s.roadBuffers);
  const colorMode = useAppStore((s) => s.colorMode);
  const layers = useAppStore((s) => s.layers);
  const selectionMode = useAppStore((s) => s.selectionMode);
  const selectedBbox = useAppStore((s) => s.selectedBbox);
  const cameraJumpTarget = useAppStore((s) => s.cameraJumpTarget);
  const setSelectedBbox = useAppStore((s) => s.setSelectedBbox);
  const setHoverInfo = useAppStore((s) => s.setHoverInfo);

  // Build binary deck.gl path buffers only when roadBuffers or colorMode changes
  const binaryPathData = useMemo(() => {
    if (!roadBuffers) return null;
    return buildDeckPathBinary(roadBuffers, colorMode);
  }, [roadBuffers, colorMode]);

  // Initialize MapLibre GL + deck.gl overlay once
  useEffect(() => {
    if (!containerRef.current || mapRef.current) return;

    const map = new maplibregl.Map({
      container: containerRef.current,
      style: buildDarkUrbanStyle(),
      center: [14.42076, 50.08804], // Prague default view
      zoom: 12.6,
      pitch: 46,
      bearing: -15,
      maxPitch: 75,
    });

    const overlay = new MapboxOverlay({
      interleaved: false,
      layers: [],
    });

    map.addControl(overlay as unknown as maplibregl.IControl);
    map.addControl(new maplibregl.NavigationControl({ visualizePitch: true }), "bottom-right");

    mapRef.current = map;
    overlayRef.current = overlay;

    return () => {
      overlay.finalize();
      map.remove();
      mapRef.current = null;
      overlayRef.current = null;
    };
  }, []);

  // Respond to camera jump requests
  useEffect(() => {
    const map = mapRef.current;
    if (!map || !cameraJumpTarget) return;
    map.flyTo({
      center: [cameraJumpTarget.lon, cameraJumpTarget.lat],
      zoom: cameraJumpTarget.zoom,
      duration: 900,
    });
  }, [cameraJumpTarget]);

  // Sync 3D buildings visibility & X-Ray translucency on MapLibre basemap
  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;

    const applyBasemapProps = () => {
      if (!map.getLayer("buildings-3d")) return;
      map.setLayoutProperty(
        "buildings-3d",
        "visibility",
        layers.buildings3d ? "visible" : "none",
      );
      map.setPaintProperty(
        "buildings-3d",
        "fill-extrusion-opacity",
        layers.xray ? 0.14 : 0.82,
      );
      if (map.getLayer("landuse-urban")) {
        map.setPaintProperty("landuse-urban", "fill-opacity", layers.xray ? 0.12 : 0.6);
      }
      if (map.getLayer("landuse-park")) {
        map.setPaintProperty("landuse-park", "fill-opacity", layers.xray ? 0.15 : 0.75);
      }
      if (map.getLayer("basemap-roads")) {
        map.setPaintProperty("basemap-roads", "line-opacity", layers.xray ? 0.18 : 0.65);
      }
    };

    if (map.isStyleLoaded()) {
      applyBasemapProps();
    } else {
      map.once("load", applyBasemapProps);
    }
  }, [layers.buildings3d, layers.xray]);

  // Handle interactive BBox rectangle selection & throttled DEM elevation hover
  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;

    if (selectionMode) {
      map.dragPan.disable();
      map.getCanvas().style.cursor = "crosshair";
    } else {
      map.dragPan.enable();
      map.getCanvas().style.cursor = "";
      dragStartRef.current = null;
      setDraftBbox(null);
    }

    const onMouseDown = (ev: maplibregl.MapMouseEvent) => {
      if (!selectionMode) return;
      dragStartRef.current = { lon: ev.lngLat.lng, lat: ev.lngLat.lat };
    };

    const onMouseMove = (ev: maplibregl.MapMouseEvent) => {
      if (selectionMode && dragStartRef.current) {
        const s = dragStartRef.current;
        const e = ev.lngLat;
        const min_lon = Math.min(s.lon, e.lng);
        const max_lon = Math.max(s.lon, e.lng);
        const min_lat = Math.min(s.lat, e.lat);
        const max_lat = Math.max(s.lat, e.lat);
        if (max_lon - min_lon > 1e-4 && max_lat - min_lat > 1e-4) {
          setDraftBbox({ min_lon, min_lat, max_lon, max_lat });
        }
        return;
      }

      if (!activeCity) return;
      const now = performance.now();
      if (now - lastSampleTsRef.current < 80) return;
      lastSampleTsRef.current = now;

      const lon = ev.lngLat.lng;
      const lat = ev.lngLat.lat;
      void sampleElevation(lon, lat).then((sample) => {
        if (sample) {
          setHoverInfo({ ...sample, lon, lat });
        }
      });
    };

    const onMouseUp = (ev: maplibregl.MapMouseEvent) => {
      if (!selectionMode || !dragStartRef.current) return;
      const s = dragStartRef.current;
      dragStartRef.current = null;
      const e = ev.lngLat;
      const min_lon = Math.min(s.lon, e.lng);
      const max_lon = Math.max(s.lon, e.lng);
      const min_lat = Math.min(s.lat, e.lat);
      const max_lat = Math.max(s.lat, e.lat);
      setDraftBbox(null);
      if (max_lon - min_lon > 1e-4 && max_lat - min_lat > 1e-4) {
        setSelectedBbox({ min_lon, min_lat, max_lon, max_lat });
      }
    };

    map.on("mousedown", onMouseDown);
    map.on("mousemove", onMouseMove);
    map.on("mouseup", onMouseUp);

    return () => {
      map.off("mousedown", onMouseDown);
      map.off("mousemove", onMouseMove);
      map.off("mouseup", onMouseUp);
    };
  }, [selectionMode, activeCity, setSelectedBbox, setHoverInfo]);

  // Update deck.gl GPU layers cleanly on state changes
  useEffect(() => {
    const overlay = overlayRef.current;
    if (!overlay) return;

    const deckLayers: Layer[] = [];
    const origin: [number, number, number] | null = activeCity
      ? [activeCity.meta.proj.origin.lon, activeCity.meta.proj.origin.lat, 0]
      : null;

    if (activeCity && origin) {
      if (layers.water && activeCity.water_bodies.length > 0) {
        deckLayers.push(
          new PolygonLayer({
            id: "city-water-bodies",
            data: activeCity.water_bodies,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPolygon: (d) => d.polygon,
            getFillColor: (d) => (d.is_river ? [14, 116, 144, 95] : [30, 64, 175, 80]),
            getLineColor: [56, 189, 248, 160],
            lineWidthMinPixels: 1,
            stroked: true,
            filled: true,
          }),
        );
      }

      if (layers.roads && binaryPathData) {
        deckLayers.push(
          new PathLayer({
            id: `city-roads-${colorMode}`,
            data: binaryPathData,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            widthUnits: "meters",
            widthMinPixels: 1,
            widthMaxPixels: 9,
            capRounded: false,
            jointRounded: false,
            opacity: layers.xray ? 0.55 : 0.92,
          }),
        );
      }

      if (layers.gateways && activeCity.gateways.length > 0) {
        deckLayers.push(
          new ScatterplotLayer({
            id: "city-gateways",
            data: activeCity.gateways,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d) => [d.x, d.y, 4],
            getRadius: (d) => 22 + d.inflow_weight * 8,
            radiusMinPixels: 5,
            radiusMaxPixels: 14,
            getFillColor: [245, 158, 11, 225],
            getLineColor: [255, 255, 255, 230],
            lineWidthMinPixels: 1.5,
            stroked: true,
          }),
        );
      }
    }

    const boxToDraw = draftBbox ?? selectedBbox;
    if (boxToDraw) {
      const ring: [number, number][] = [
        [boxToDraw.min_lon, boxToDraw.min_lat],
        [boxToDraw.max_lon, boxToDraw.min_lat],
        [boxToDraw.max_lon, boxToDraw.max_lat],
        [boxToDraw.min_lon, boxToDraw.max_lat],
        [boxToDraw.min_lon, boxToDraw.min_lat],
      ];
      deckLayers.push(
        new PolygonLayer({
          id: "selection-bbox",
          data: [{ polygon: ring }],
          getPolygon: (d) => d.polygon,
          getFillColor: draftBbox ? [56, 189, 248, 45] : [56, 189, 248, 18],
          getLineColor: [56, 189, 248, 235],
          lineWidthMinPixels: 2,
          stroked: true,
          filled: true,
        }),
      );
    }

    overlay.setProps({ layers: deckLayers });
  }, [activeCity, binaryPathData, colorMode, layers, selectedBbox, draftBbox]);

  return <div ref={containerRef} className="w-full h-full" />;
}
