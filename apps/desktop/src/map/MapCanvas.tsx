import { COORDINATE_SYSTEM, type Layer } from "@deck.gl/core";
import { TripsLayer } from "@deck.gl/geo-layers";
import {
  ArcLayer,
  LineLayer,
  PathLayer,
  PolygonLayer,
  ScatterplotLayer,
} from "@deck.gl/layers";
import { MapboxOverlay } from "@deck.gl/mapbox";
import maplibregl from "maplibre-gl";
import { useEffect, useMemo, useRef, useState } from "react";
import { buildDeckPathBinary, buildDeckTripsBinary } from "../ipc/binary";
import { isTauriRuntime, sampleElevation } from "../ipc/client";
import type {
  DepotDto,
  DesireLine,
  H3ZoneSummary,
  IsochroneHex,
  TransitLineDto,
  TransitStopDto,
} from "../ipc/types";
import { useAppStore } from "../store/appStore";
import { buildDarkUrbanStyle } from "./mapStyle";

export function MapCanvas() {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<maplibregl.Map | null>(null);
  const overlayRef = useRef<MapboxOverlay | null>(null);
  const dragStartRef = useRef<{ lon: number; lat: number } | null>(null);
  const lastSampleTsRef = useRef<number>(0);

  const [cursorLonLat, setCursorLonLat] = useState<[number, number] | null>(null);

  const activeCity = useAppStore((s) => s.activeCity);
  const roadBuffers = useAppStore((s) => s.roadBuffers);
  const simResult = useAppStore((s) => s.simResult);
  const edgeLoads = useAppStore((s) => s.edgeLoads);
  const trajectories = useAppStore((s) => s.trajectories);
  const simTimeSec = useAppStore((s) => s.simTimeSec);
  const isPlaying = useAppStore((s) => s.isPlaying);
  const playbackSpeed = useAppStore((s) => s.playbackSpeed);
  const h3Metric = useAppStore((s) => s.h3Metric);

  const colorMode = useAppStore((s) => s.colorMode);
  const layers = useAppStore((s) => s.layers);
  const selectionMode = useAppStore((s) => s.selectionMode);
  const selectedBbox = useAppStore((s) => s.selectedBbox);
  const draftBbox = useAppStore((s) => s.draftBbox);
  const editorTool = useAppStore((s) => s.editorTool);
  const draftWaypoints = useAppStore((s) => s.draftWaypoints);
  const transitSnapshot = useAppStore((s) => s.transitSnapshot);
  const selectedLineId = useAppStore((s) => s.selectedLineId);
  const isochroneResult = useAppStore((s) => s.isochroneResult);
  const cameraJumpTarget = useAppStore((s) => s.cameraJumpTarget);
  const setSelectedBbox = useAppStore((s) => s.setSelectedBbox);
  const setDraftBbox = useAppStore((s) => s.setDraftBbox);
  const setSelectionMode = useAppStore((s) => s.setSelectionMode);
  const setMapCenter = useAppStore((s) => s.setMapCenter);
  const setHoveredEntity = useAppStore((s) => s.setHoveredEntity);
  const setHoverInfo = useAppStore((s) => s.setHoverInfo);
  const setSimTimeSec = useAppStore((s) => s.setSimTimeSec);
  const addDraftWaypoint = useAppStore((s) => s.addDraftWaypoint);
  const placeDepotAt = useAppStore((s) => s.placeDepotAt);
  const computeIsochroneAt = useAppStore((s) => s.computeIsochroneAt);
  const selectLineForProfile = useAppStore((s) => s.selectLineForProfile);

  const currentTimeBin = Math.min(95, Math.max(0, Math.floor(simTimeSec / 900)));

  // Rebuild binary deck.gl path buffers ONLY when roads, colorMode, edgeLoads, or 15-min bin changes
  const binaryPathData = useMemo(() => {
    if (!roadBuffers) return null;
    return buildDeckPathBinary(roadBuffers, colorMode, edgeLoads, currentTimeBin);
  }, [roadBuffers, colorMode, edgeLoads, currentTimeBin]);

  // Build binary TripsLayer buffer ONCE per simulation run
  const binaryTripsData = useMemo(() => {
    if (!trajectories || trajectories.numTrips === 0) return null;
    return buildDeckTripsBinary(trajectories);
  }, [trajectories]);

  // Precompute max H3 value for clean height normalization
  const h3MaxVal = useMemo(() => {
    if (!simResult) return 1;
    let m = 1;
    for (const z of simResult.patterns.zones) {
      const v = h3Metric === "residents" ? z.residents : z.jobs;
      if (v > m) m = v;
    }
    return m;
  }, [simResult, h3Metric]);

  const maxDesireTrips = useMemo(() => {
    if (!simResult || simResult.patterns.top_desire_lines.length === 0) return 1;
    return Math.max(1, simResult.patterns.top_desire_lines[0].daily_trips);
  }, [simResult]);

  // On-demand playback loop: runs ONLY while `isPlaying` is true (zero idle GPU spin)
  useEffect(() => {
    if (!isPlaying || !trajectories) return;
    let rafId = 0;
    let lastTs = performance.now();

    const tick = (now: number) => {
      const dtSec = Math.min(0.1, (now - lastTs) / 1000);
      lastTs = now;
      const cur = useAppStore.getState().simTimeSec;
      setSimTimeSec(cur + dtSec * playbackSpeed);
      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [isPlaying, playbackSpeed, trajectories, setSimTimeSec]);

  // Initialize MapLibre GL + deck.gl overlay once
  useEffect(() => {
    if (!containerRef.current || mapRef.current) return;

    const map = new maplibregl.Map({
      container: containerRef.current,
      style: buildDarkUrbanStyle(),
      center: [14.42076, 50.08804],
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

    const onMoveEnd = () => {
      const c = map.getCenter();
      setMapCenter(c.lng, c.lat);
    };
    map.on("moveend", onMoveEnd);

    mapRef.current = map;
    overlayRef.current = overlay;

    return () => {
      map.off("moveend", onMoveEnd);
      overlay.finalize();
      map.remove();
      mapRef.current = null;
      overlayRef.current = null;
    };
  }, [setMapCenter]);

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
      for (const lbl of ["label-places", "label-streets", "label-water"]) {
        if (map.getLayer(lbl)) {
          map.setPaintProperty(lbl, "text-opacity", layers.xray ? 0.2 : 0.75);
        }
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
      map.getCanvas().style.cursor = editorTool === "inspect" ? "" : "crosshair";
      dragStartRef.current = null;
      setDraftBbox(null);
    }

    const onClick = (ev: maplibregl.MapMouseEvent) => {
      if (selectionMode || !activeCity) return;
      const lon = ev.lngLat.lng;
      const lat = ev.lngLat.lat;
      if (
        editorTool === "draw_metro" ||
        editorTool === "draw_tram" ||
        editorTool === "draw_brt" ||
        editorTool === "draw_bus"
      ) {
        addDraftWaypoint(lon, lat);
      } else if (editorTool === "place_depot") {
        void placeDepotAt(lon, lat);
      } else if (editorTool === "isochrone") {
        void computeIsochroneAt(lon, lat);
      }
    };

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

      if (editorTool.startsWith("draw_")) {
        setCursorLonLat([ev.lngLat.lng, ev.lngLat.lat]);
      } else {
        setCursorLonLat(null);
      }

      if (!activeCity || !isTauriRuntime()) return;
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
        // Auto-exit selection mode so user immediately regains map pan/zoom!
        setSelectionMode(false);
      }
    };

    map.on("click", onClick);
    map.on("mousedown", onMouseDown);
    map.on("mousemove", onMouseMove);
    map.on("mouseup", onMouseUp);

    return () => {
      map.off("click", onClick);
      map.off("mousedown", onMouseDown);
      map.off("mousemove", onMouseMove);
      map.off("mouseup", onMouseUp);
    };
  }, [
    selectionMode,
    editorTool,
    activeCity,
    setSelectedBbox,
    setDraftBbox,
    setSelectionMode,
    setHoverInfo,
    addDraftWaypoint,
    placeDepotAt,
    computeIsochroneAt,
  ]);

  // Update deck.gl GPU layers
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

      if (layers.h3Hexes && simResult && simResult.patterns.zones.length > 0) {
        deckLayers.push(
          new PolygonLayer<H3ZoneSummary>({
            id: `h3-demand-${h3Metric}`,
            data: simResult.patterns.zones,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            extruded: true,
            wireframe: false,
            getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y]),
            getElevation: (d) => {
              const v = h3Metric === "residents" ? d.residents : d.jobs;
              return (v / h3MaxVal) * 260;
            },
            getFillColor: (d) => {
              const v = h3Metric === "residents" ? d.residents : d.jobs;
              const t = Math.min(1, v / h3MaxVal);
              if (h3Metric === "residents") {
                return [
                  Math.round(30 + 30 * t),
                  Math.round(110 + 115 * t),
                  Math.round(180 + 75 * t),
                  135,
                ];
              }
              return [
                Math.round(190 + 65 * t),
                Math.round(70 + 120 * (1 - t)),
                Math.round(40 + 40 * t),
                145,
              ];
            },
          }),
        );
      }

      if (layers.isochrone && isochroneResult && isochroneResult.hexes.length > 0) {
        deckLayers.push(
          new PolygonLayer<IsochroneHex>({
            id: `isochrone-hexes-${isochroneResult.mode}`,
            data: isochroneResult.hexes,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y, 1.5]),
            getFillColor: (d) =>
              d.band === 0
                ? [16, 185, 129, 105]
                : d.band === 1
                  ? [245, 158, 11, 82]
                  : [244, 63, 94, 62],
            getLineColor: (d) =>
              d.band === 0
                ? [52, 211, 153, 180]
                : d.band === 1
                  ? [251, 191, 36, 145]
                  : [251, 113, 133, 115],
            lineWidthMinPixels: 1,
            stroked: true,
            filled: true,
          }),
        );
        deckLayers.push(
          new ScatterplotLayer({
            id: "isochrone-origin-pin",
            data: [isochroneResult.origin_xy],
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d) => [d.x, d.y, 12],
            getRadius: 48,
            radiusMinPixels: 7,
            radiusMaxPixels: 16,
            getFillColor: [255, 255, 255, 245],
            getLineColor: [16, 185, 129, 255],
            lineWidthMinPixels: 3,
            stroked: true,
          }),
        );
      }

      if (layers.roads && binaryPathData) {
        deckLayers.push(
          new PathLayer({
            id: `city-roads-${colorMode}-${colorMode === "congestion" ? currentTimeBin : 0}`,
            data: binaryPathData,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            widthUnits: "meters",
            widthMinPixels: 1,
            widthMaxPixels: 9,
            capRounded: false,
            jointRounded: false,
            opacity: layers.xray ? 0.5 : 0.88,
          }),
        );
      }

      if (layers.agents && binaryTripsData) {
        deckLayers.push(
          new TripsLayer({
            id: "sim-agent-trips",
            data: binaryTripsData as never,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            currentTime: simTimeSec,
            trailLength: 160,
            widthUnits: "meters",
            getWidth: 4.5,
            widthMinPixels: 2,
            widthMaxPixels: 6,
            capRounded: true,
            jointRounded: true,
            fadeTrail: true,
            opacity: 0.95,
          }),
        );
      }

      if (layers.desireLines && simResult && simResult.patterns.top_desire_lines.length > 0) {
        deckLayers.push(
          new ArcLayer<DesireLine>({
            id: "demand-desire-lines",
            data: simResult.patterns.top_desire_lines.slice(0, 80),
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getSourcePosition: (d) => [d.from_xy.x, d.from_xy.y, 12],
            getTargetPosition: (d) => [d.to_xy.x, d.to_xy.y, 12],
            getSourceColor: [56, 189, 248, 170],
            getTargetColor: [244, 114, 182, 200],
            getWidth: (d) => 1.2 + (d.daily_trips / maxDesireTrips) * 6.0,
            getHeight: 0.35,
            greatCircle: false,
          }),
        );
      }

      if (layers.transit && transitSnapshot) {
        const surfaceLines = transitSnapshot.lines.filter((l) => l.mode !== "Metro");
        const metroLines = transitSnapshot.lines.filter((l) => l.mode === "Metro");

        if (surfaceLines.length > 0) {
          deckLayers.push(
            new PathLayer<TransitLineDto>({
              id: `transit-surface-lines-${selectedLineId ?? "none"}`,
              data: surfaceLines,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const l = info.object;
                  setHoveredEntity({
                    title: `${l.name} (${l.mode})`,
                    subtitle: `${l.length_km.toFixed(1)} km · ${l.stop_count} stops · ${Math.round(l.peak_headway_s / 60)}m headway`,
                    detail: `Max grade ${l.max_grade_pct.toFixed(1)}% · ${l.total_fleet} veh · Click for profile`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredEntity(null);
                }
              },
              onClick: (info) => {
                if (info.object) {
                  void selectLineForProfile(info.object.id);
                }
              },
              getPath: (d) =>
                d.path_xy_depth.map(([x, y]): [number, number, number] => [x, y, 7]),
              getColor: (d) => [
                d.color[0],
                d.color[1],
                d.color[2],
                selectedLineId === null || selectedLineId === d.id ? 240 : 120,
              ],
              getWidth: (d) =>
                selectedLineId === d.id ? 14 : d.mode === "Tram" || d.mode === "Brt" ? 9 : 6,
              widthUnits: "meters",
              widthMinPixels: 3,
              widthMaxPixels: 14,
              capRounded: true,
              jointRounded: true,
            }),
          );
        }

        if (metroLines.length > 0) {
          // X-Ray 3D lift: place surface reference at z=100m so underground depths render cleanly
          // above MapLibre's terrain clipping plane at z = 100 - depth_m!
          const xrayLift = layers.xray ? 100 : 0;
          deckLayers.push(
            new PathLayer<TransitLineDto>({
              id: `transit-metro-lines-${layers.xray ? "xray" : "flat"}-${selectedLineId ?? "none"}`,
              data: metroLines,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const l = info.object;
                  setHoveredEntity({
                    title: `${l.name} (${l.mode})`,
                    subtitle: `${l.length_km.toFixed(1)} km · ${l.stop_count} stops · ${Math.round(l.peak_headway_s / 60)}m headway`,
                    detail: `Max grade ${l.max_grade_pct.toFixed(1)}% · ${l.total_fleet} veh · Click for profile`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredEntity(null);
                }
              },
              onClick: (info) => {
                if (info.object) {
                  void selectLineForProfile(info.object.id);
                }
              },
              getPath: (d) =>
                d.path_xy_depth.map(
                  ([x, y, depth]): [number, number, number] => [
                    x,
                    y,
                    layers.xray ? Math.max(4, xrayLift - depth) : 9,
                  ],
                ),
              getColor: (d) => [
                d.color[0],
                d.color[1],
                d.color[2],
                selectedLineId === null || selectedLineId === d.id ? 255 : 130,
              ],
              getWidth: (d) => (selectedLineId === d.id ? 18 : 13),
              widthUnits: "meters",
              widthMinPixels: 4,
              widthMaxPixels: 16,
              capRounded: true,
              jointRounded: true,
            }),
          );

          // In X-Ray mode, draw glowing vertical elevator/escalator shafts from street level down to deep metro platforms
          if (layers.xray) {
            const metroStops = transitSnapshot.stops.filter((s) => s.mode === "Metro");
            if (metroStops.length > 0) {
              deckLayers.push(
                new LineLayer<TransitStopDto>({
                  id: "transit-metro-xray-shafts",
                  data: metroStops,
                  coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
                  coordinateOrigin: origin,
                  getSourcePosition: (d) => [d.x, d.y, xrayLift],
                  getTargetPosition: (d) => [d.x, d.y, Math.max(4, xrayLift - d.depth_m)],
                  getColor: [167, 139, 250, 235],
                  getWidth: 4,
                  widthUnits: "pixels",
                }),
              );
            }
          }
        }

        if (transitSnapshot.stops.length > 0) {
          deckLayers.push(
            new ScatterplotLayer<TransitStopDto>({
              id: `transit-stops-${layers.xray ? "xray" : "flat"}`,
              data: transitSnapshot.stops,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const s = info.object;
                  setHoveredEntity({
                    title: s.name,
                    subtitle: `${s.mode} Station${s.depth_m > 0.5 ? ` · Depth -${s.depth_m.toFixed(0)}m` : " · Street level"}`,
                    detail: `Vertical access ${Math.round(s.vertical_access_s)}s`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredEntity(null);
                }
              },
              getPosition: (d) => [
                d.x,
                d.y,
                d.mode === "Metro" && layers.xray ? Math.max(4, 100 - d.depth_m) : 11,
              ],
              getRadius: (d) => (d.mode === "Metro" ? 34 : 20),
              radiusMinPixels: 3.5,
              radiusMaxPixels: 9,
              getFillColor: [250, 250, 250, 240],
              getLineColor: (d) =>
                d.mode === "Metro"
                  ? [139, 92, 246, 255]
                  : d.mode === "Tram"
                    ? [239, 68, 68, 255]
                    : d.mode === "Brt"
                      ? [245, 158, 11, 255]
                      : [56, 189, 248, 255],
              lineWidthMinPixels: 2,
              stroked: true,
            }),
          );
        }

        if (transitSnapshot.depots.length > 0) {
          deckLayers.push(
            new ScatterplotLayer<DepotDto>({
              id: "transit-depots",
              data: transitSnapshot.depots,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const d = info.object;
                  setHoveredEntity({
                    title: d.name,
                    subtitle: `${d.mode} Depot · ${d.capacity_vehicles} vehicles`,
                    detail: `Land cost multiplier ${d.land_cost_mult.toFixed(1)}x`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredEntity(null);
                }
              },
              getPosition: (d) => [d.x, d.y, 14],
              getRadius: 55,
              radiusMinPixels: 7,
              radiusMaxPixels: 16,
              getFillColor: [168, 85, 247, 230],
              getLineColor: [254, 240, 138, 255],
              lineWidthMinPixels: 2.5,
              stroked: true,
            }),
          );
        }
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

    if (draftWaypoints.length > 0) {
      const previewPath =
        cursorLonLat && editorTool.startsWith("draw_")
          ? [...draftWaypoints, cursorLonLat]
          : draftWaypoints;
      if (previewPath.length >= 2) {
        deckLayers.push(
          new PathLayer({
            id: "transit-draft-path",
            data: [{ path: previewPath }],
            getPath: (d) => d.path,
            getColor: [56, 189, 248, 235],
            getWidth: 5,
            widthUnits: "pixels",
            capRounded: true,
            jointRounded: true,
          }),
        );
      }
      deckLayers.push(
        new ScatterplotLayer({
          id: "transit-draft-points",
          data: draftWaypoints,
          getPosition: (d) => d,
          getRadius: 6,
          radiusUnits: "pixels",
          getFillColor: [255, 255, 255, 255],
          getLineColor: [56, 189, 248, 255],
          lineWidthMinPixels: 2.5,
          stroked: true,
        }),
      );
    }

    overlay.setProps({ layers: deckLayers });
  }, [
    activeCity,
    binaryPathData,
    binaryTripsData,
    simResult,
    simTimeSec,
    currentTimeBin,
    h3Metric,
    h3MaxVal,
    maxDesireTrips,
    colorMode,
    layers,
    selectedBbox,
    draftBbox,
    transitSnapshot,
    selectedLineId,
    isochroneResult,
    draftWaypoints,
    cursorLonLat,
    editorTool,
    selectLineForProfile,
    setHoveredEntity,
  ]);

  return <div ref={containerRef} className="w-full h-full" />;
}
