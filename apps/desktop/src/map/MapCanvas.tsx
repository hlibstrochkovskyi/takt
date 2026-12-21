import { COORDINATE_SYSTEM, MapView, type Layer } from "@deck.gl/core";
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
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  buildDeckPathBinary,
  buildDeckTripsBinarySplit,
  extractTrajectoryPath,
  findTrajectorySlot,
  sampleTrajectorySlotAtTime,
  type RoadColorWidthBuffers,
} from "../ipc/binary";
import { isTauriRuntime, sampleElevation } from "../ipc/client";
import type {
  DemandBrushEntry,
  DepotDto,
  DesireLine,
  H3ZoneSummary,
  IsochroneHex,
  PreviewLineDto,
  SelectLinkEdgeDto,
  SelectLinkOdDto,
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
  const lastDeckClickTsRef = useRef<number>(0);

  const [cursorLonLat, setCursorLonLat] = useState<[number, number] | null>(null);

  const activeCity = useAppStore((s) => s.activeCity);
  const roadBuffers = useAppStore((s) => s.roadBuffers);
  const simResult = useAppStore((s) => s.simResult);
  const edgeLoads = useAppStore((s) => s.edgeLoads);
  const baselineEdgeLoads = useAppStore((s) => s.baselineEdgeLoads);
  const trajectories = useAppStore((s) => s.trajectories);
  const demandBrushes = useAppStore((s) => s.demandBrushes);
  const isOptimizing = useAppStore((s) => s.isOptimizing);
  const optPreviewLines = useAppStore((s) => s.optPreviewLines);
  const cordonEnabled = useAppStore((s) => s.cordonEnabled);
  const cordonRadiusM = useAppStore((s) => s.cordonRadiusM);
  const cordonTollUsd = useAppStore((s) => s.cordonTollUsd);
  const selectLinkResult = useAppStore((s) => s.selectLinkResult);
  const inspectedStop = useAppStore((s) => s.inspectedStop);
  const inspectedAgent = useAppStore((s) => s.inspectedAgent);
  const followAgent = useAppStore((s) => s.followAgent);
  // Subscribe ONLY to the 15-minute bin when congestion or delta coloring is active — NEVER to raw 60fps `simTimeSec`!
  const effectiveTimeBin = useAppStore((s) =>
    s.colorMode === "congestion" || s.colorMode === "delta"
      ? Math.min(95, Math.max(0, Math.floor(s.simTimeSec / 900)))
      : 0,
  );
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
  const [hoveredLineId, setHoveredLineId] = useState<number | null>(null);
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
  const placeDemandBrushAt = useAppStore((s) => s.placeDemandBrushAt);
  const computeIsochroneAt = useAppStore((s) => s.computeIsochroneAt);
  const selectLineForProfile = useAppStore((s) => s.selectLineForProfile);
  const runSelectLinkAt = useAppStore((s) => s.runSelectLinkAt);
  const inspectTransitStop = useAppStore((s) => s.inspectTransitStop);
  const inspectAgentByTripId = useAppStore((s) => s.inspectAgentByTripId);
  const setFollowAgent = useAppStore((s) => s.setFollowAgent);

  // Ping-pong pre-allocated TypedArray pair: 0 heap allocations on 15-min scrubbing,
  // while guaranteeing alternating array identities so deck.gl uploads ONLY color/width to GPU.
  const roadAttrPoolRef = useRef<{
    numVertices: number;
    parity: number;
    buffers: [RoadColorWidthBuffers, RoadColorWidthBuffers];
  } | null>(null);

  // Rebuild binary deck.gl path attributes ONLY when roads, colorMode, edgeLoads, or active congestion bin changes
  const binaryPathData = useMemo(() => {
    if (!roadBuffers) return null;
    const nv = roadBuffers.numVertices;
    let pool = roadAttrPoolRef.current;
    if (!pool || pool.numVertices !== nv) {
      pool = {
        numVertices: nv,
        parity: 0,
        buffers: [
          {
            numVertices: nv,
            colors: new Uint8Array(nv * 4),
            widths: new Float32Array(nv),
          },
          {
            numVertices: nv,
            colors: new Uint8Array(nv * 4),
            widths: new Float32Array(nv),
          },
        ],
      };
      roadAttrPoolRef.current = pool;
    }
    const targetBuf = pool.buffers[pool.parity];
    pool.parity ^= 1;
    return buildDeckPathBinary(
      roadBuffers,
      colorMode,
      edgeLoads,
      effectiveTimeBin,
      targetBuf,
      baselineEdgeLoads,
    );
  }, [roadBuffers, colorMode, edgeLoads, baselineEdgeLoads, effectiveTimeBin]);

  // Build split binary TripsLayer buffers ONCE per simulation run (surface vs vivid PT capsules)
  const binaryTripsData = useMemo(() => {
    if (!trajectories || trajectories.numTrips === 0) return null;
    return buildDeckTripsBinarySplit(trajectories);
  }, [trajectories]);

  // Memoize all derived deck.gl data arrays so layer updates never trigger false GPU diffs
  const activeCityOrigin = useMemo<[number, number, number] | null>(
    () =>
      activeCity
        ? [activeCity.meta.proj.origin.lon, activeCity.meta.proj.origin.lat, 0]
        : null,
    [activeCity],
  );

  const desireLinesTop80 = useMemo(
    () => (simResult ? simResult.patterns.top_desire_lines.slice(0, 80) : []),
    [simResult],
  );

  const surfaceLines = useMemo(
    () => (transitSnapshot ? transitSnapshot.lines.filter((l) => l.mode !== "Metro") : []),
    [transitSnapshot],
  );

  const metroLines = useMemo(
    () => (transitSnapshot ? transitSnapshot.lines.filter((l) => l.mode === "Metro") : []),
    [transitSnapshot],
  );

  const metroStops = useMemo(
    () => (transitSnapshot ? transitSnapshot.stops.filter((s) => s.mode === "Metro") : []),
    [transitSnapshot],
  );

  const isochroneOriginData = useMemo(
    () => (isochroneResult ? [isochroneResult.origin_xy] : []),
    [isochroneResult],
  );

  const bboxRingData = useMemo(() => {
    const boxToDraw = draftBbox ?? selectedBbox;
    if (!boxToDraw) return null;
    const ring: [number, number][] = [
      [boxToDraw.min_lon, boxToDraw.min_lat],
      [boxToDraw.max_lon, boxToDraw.min_lat],
      [boxToDraw.max_lon, boxToDraw.max_lat],
      [boxToDraw.min_lon, boxToDraw.max_lat],
      [boxToDraw.min_lon, boxToDraw.min_lat],
    ];
    return [{ polygon: ring }];
  }, [draftBbox, selectedBbox]);

  const draftPathData = useMemo(() => {
    if (draftWaypoints.length === 0) return null;
    const previewPath =
      cursorLonLat && editorTool.startsWith("draw_")
        ? [...draftWaypoints, cursorLonLat]
        : draftWaypoints;
    return previewPath.length >= 2 ? [{ path: previewPath }] : null;
  }, [draftWaypoints, cursorLonLat, editorTool]);

  // Precompute max H3 value for clean height normalization
  const h3MaxVal = useMemo(() => {
    if (!simResult) return 1;
    let m = 1;
    for (const z of simResult.patterns.zones) {
      const v =
        h3Metric === "residents"
          ? z.residents
          : h3Metric === "jobs"
            ? z.jobs
            : z.residents + z.jobs;
      if (v > m) m = v;
    }
    return m;
  }, [simResult, h3Metric]);

  const maxDesireTrips = useMemo(() => {
    if (!simResult || simResult.patterns.top_desire_lines.length === 0) return 1;
    return Math.max(1, simResult.patterns.top_desire_lines[0].daily_trips);
  }, [simResult]);

  // Keep non-trip layers in refs so 60fps TripsLayer playback updates ONLY the TripsLayer uniform!
  const baseLayersBeforeTripsRef = useRef<Layer[]>([]);
  const baseLayersAfterTripsRef = useRef<Layer[]>([]);
  const liveTimeRef = useRef<number>(useAppStore.getState().simTimeSec);
  const agentsVisibleRef = useRef<boolean>(layers.agents);
  agentsVisibleRef.current = layers.agents;
  const binaryTripsRef = useRef(binaryTripsData);
  binaryTripsRef.current = binaryTripsData;
  const originRef = useRef(activeCityOrigin);
  originRef.current = activeCityOrigin;
  const rawTrajectoriesRef = useRef(trajectories);
  rawTrajectoriesRef.current = trajectories;
  const activeCityRef = useRef(activeCity);
  activeCityRef.current = activeCity;
  // Pre-resolve followed agent's trajectory slot & full route polyline ONCE (O(1) per frame during 60fps follow!)
  const followedSlot = useMemo(() => {
    if (!trajectories || !inspectedAgent) return -1;
    return findTrajectorySlot(trajectories, inspectedAgent.selected_trip_id);
  }, [trajectories, inspectedAgent]);
  const followedPath = useMemo(() => {
    if (!trajectories || followedSlot < 0) return null;
    return extractTrajectoryPath(trajectories, followedSlot, 18);
  }, [trajectories, followedSlot]);
  // Stable data container reference so PathLayer NEVER re-tessellates on 60 FPS playback!
  const followedPathData = useMemo(
    () => (followedPath ? [{ path: followedPath }] : null),
    [followedPath],
  );
  const followedEndpoints = useMemo(() => {
    if (!followedPath || followedPath.length < 2) return null;
    return [
      { pos: followedPath[0], color: [52, 211, 153, 255] as [number, number, number, number] },
      {
        pos: followedPath[followedPath.length - 1],
        color: [251, 191, 36, 255] as [number, number, number, number],
      },
    ];
  }, [followedPath]);
  const followedSlotRef = useRef(followedSlot);
  followedSlotRef.current = followedSlot;
  const followedPathDataRef = useRef(followedPathData);
  followedPathDataRef.current = followedPathData;
  const followedEndpointsRef = useRef(followedEndpoints);
  followedEndpointsRef.current = followedEndpoints;

  const followAgentRef = useRef(followAgent);
  followAgentRef.current = followAgent;
  const inspectedAgentRef = useRef(inspectedAgent);
  inspectedAgentRef.current = inspectedAgent;
  const editorToolRef = useRef(editorTool);
  editorToolRef.current = editorTool;
  const selectionModeRef = useRef(selectionMode);
  selectionModeRef.current = selectionMode;
  const simResultRef = useRef(simResult);
  simResultRef.current = simResult;
  const inspectAgentFnRef = useRef(inspectAgentByTripId);
  inspectAgentFnRef.current = inspectAgentByTripId;
  const runSelectLinkFnRef = useRef(runSelectLinkAt);
  runSelectLinkFnRef.current = runSelectLinkAt;

  const centerOnFollowedAgent = useCallback((timeSec: number, clampEndpoints: boolean) => {
    if (
      !followAgentRef.current ||
      followedSlotRef.current < 0 ||
      !rawTrajectoriesRef.current ||
      !activeCityRef.current ||
      !mapRef.current
    ) {
      return;
    }
    const pt = sampleTrajectorySlotAtTime(
      rawTrajectoriesRef.current,
      followedSlotRef.current,
      timeSec,
      clampEndpoints,
    );
    if (!pt) return;
    const proj = activeCityRef.current.meta.proj;
    const lon = proj.origin.lon + pt[0] / proj.meters_per_deg_lon;
    const lat = proj.origin.lat + pt[1] / proj.meters_per_deg_lat;
    mapRef.current.easeTo({ center: [lon, lat], duration: 0, animate: false });
  }, []);

  const pushDeckLayers = useCallback((timeSec: number) => {
    const overlay = overlayRef.current;
    if (!overlay) return;
    const before = baseLayersBeforeTripsRef.current;
    const after = baseLayersAfterTripsRef.current;
    const tripsData = binaryTripsRef.current;
    const origin = originRef.current;

    if (agentsVisibleRef.current && tripsData && origin) {
      const dynamicLayers: Layer[] = [];
      if (tripsData.surface) {
        dynamicLayers.push(
          new TripsLayer({
            id: "sim-agent-trips",
            data: tripsData.surface as never,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            currentTime: timeSec,
            trailLength: 28,
            widthUnits: "meters",
            getWidth: 3.4,
            widthMinPixels: 2,
            widthMaxPixels: 5,
            capRounded: true,
            jointRounded: true,
            fadeTrail: true,
            opacity: 0.88,
            pickable: editorToolRef.current === "inspect",
            onClick: (info) => {
              if (
                editorToolRef.current === "inspect" &&
                typeof info.index === "number" &&
                info.index >= 0 &&
                info.index < tripsData.surfaceTripIds.length
              ) {
                const tripId = tripsData.surfaceTripIds[info.index];
                if (tripId !== 0xffffffff) {
                  lastDeckClickTsRef.current = performance.now();
                  void inspectAgentFnRef.current(tripId);
                }
              }
            },
          }),
        );
      }
      if (tripsData.transit) {
        dynamicLayers.push(
          new TripsLayer({
            id: "sim-pt-capsules",
            data: tripsData.transit as never,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            currentTime: timeSec,
            trailLength: 42,
            widthUnits: "meters",
            getWidth: 7.5,
            widthMinPixels: 4.5,
            widthMaxPixels: 10,
            capRounded: true,
            jointRounded: true,
            fadeTrail: true,
            opacity: 0.98,
          }),
        );
      }
      // 60-FPS Agent Spotlight: memoized static route polyline + O/D pins (0 re-tessellation!) + 1-pt live dot
      const fSlot = followedSlotRef.current;
      const fPathData = followedPathDataRef.current;
      const fEnds = followedEndpointsRef.current;
      if (fSlot >= 0 && rawTrajectoriesRef.current && fPathData && fEnds) {
        dynamicLayers.push(
          new PathLayer({
            id: "inspected-agent-path",
            data: fPathData,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPath: (d: { path: [number, number, number][] }) => d.path,
            getColor: [56, 189, 248, 225],
            getWidth: 5,
            widthUnits: "pixels",
            capRounded: true,
            jointRounded: true,
          }),
          new ScatterplotLayer({
            id: "inspected-agent-endpoints",
            data: fEnds,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d: { pos: [number, number, number] }) => [d.pos[0], d.pos[1], 21],
            getFillColor: (d: { color: [number, number, number, number] }) => d.color,
            getLineColor: [9, 9, 11, 255],
            getRadius: 24,
            radiusMinPixels: 5,
            radiusMaxPixels: 9,
            lineWidthMinPixels: 2,
            stroked: true,
          }),
        );
        const livePt = sampleTrajectorySlotAtTime(rawTrajectoriesRef.current, fSlot, timeSec, true);
        if (livePt) {
          dynamicLayers.push(
            new ScatterplotLayer({
              id: "inspected-agent-dot",
              data: [livePt],
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              getPosition: (d: [number, number]) => [d[0], d[1], 24],
              getFillColor: [255, 255, 255, 255],
              getLineColor: [56, 189, 248, 255],
              getRadius: 38,
              radiusMinPixels: 9,
              radiusMaxPixels: 16,
              lineWidthMinPixels: 3.5,
              stroked: true,
            }),
          );
        }
      }
      overlay.setProps({ layers: [...before, ...dynamicLayers, ...after] });
    } else {
      overlay.setProps({ layers: [...before, ...after] });
    }
  }, []);

  // Imperatively mirror manual TimelineDock scrubs/jumps onto GPU TripsLayer with zero React re-renders
  useEffect(() => {
    return useAppStore.subscribe((state, prev) => {
      if (state.simTimeSec !== prev.simTimeSec) {
        liveTimeRef.current = state.simTimeSec;
        if (!state.isPlaying) {
          pushDeckLayers(state.simTimeSec);
          centerOnFollowedAgent(state.simTimeSec, true);
        }
      }
    });
  }, [pushDeckLayers, centerOnFollowedAgent]);

  // Snap camera immediately when Follow Camera is toggled ON (even while paused!)
  useEffect(() => {
    if (followAgent && followedSlot >= 0) {
      centerOnFollowedAgent(liveTimeRef.current, true);
    }
  }, [followAgent, followedSlot, centerOnFollowedAgent]);

  // True 60 FPS GPU playback loop: updates TripsLayer directly on deck.gl,
  // while throttling Zustand store updates (for TimelineDock clock/slider) to ~10 Hz
  // or immediately on a 15-min congestion bin crossing.
  useEffect(() => {
    if (!isPlaying || !trajectories) return;
    let rafId = 0;
    let lastTs = performance.now();
    let lastStoreSyncTs = lastTs;
    liveTimeRef.current = useAppStore.getState().simTimeSec;
    let lastSyncedBin = Math.floor(liveTimeRef.current / 900);

    const tick = (now: number) => {
      const dtSec = Math.min(0.1, (now - lastTs) / 1000);
      lastTs = now;
      let nextTime = liveTimeRef.current + dtSec * playbackSpeed;
      if (nextTime >= 86400) nextTime %= 86400;
      liveTimeRef.current = nextTime;

      pushDeckLayers(nextTime);

      // Smooth O(1) Follow Camera without fighting user zoom/scroll!
      centerOnFollowedAgent(nextTime, false);

      const nextBin = Math.floor(nextTime / 900);
      if (now - lastStoreSyncTs >= 100 || nextBin !== lastSyncedBin) {
        lastStoreSyncTs = now;
        lastSyncedBin = nextBin;
        setSimTimeSec(nextTime);
      }
      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(rafId);
      setSimTimeSec(liveTimeRef.current);
    };
  }, [isPlaying, playbackSpeed, trajectories, setSimTimeSec, pushDeckLayers]);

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
      // Extended far clip plane so subterranean X-Ray tunnels (-12m..-120m) NEVER clip at zoom 16-20!
      // (`@deck.gl/mapbox` runtime `_getViews()` natively honors a custom `id: "mapbox"` MapView,
      // even though its `.d.ts` defaults `DeckProps<null>`.)
      views: new MapView({ id: "mapbox", farZMultiplier: 2.5 }) as never,
      layers: [],
      onClick: (info) => {
        if (info.picked && info.layer?.id !== "h3-demand-hexes") return;
        if (
          selectionModeRef.current ||
          editorToolRef.current !== "inspect" ||
          !simResultRef.current ||
          !info.coordinate
        ) {
          return;
        }
        void runSelectLinkFnRef.current(info.coordinate[0], info.coordinate[1]);
      },
    });

    map.addControl(overlay as unknown as maplibregl.IControl);
    map.addControl(new maplibregl.NavigationControl({ visualizePitch: true }), "bottom-right");

    const onMoveEnd = () => {
      if (followAgentRef.current) return;
      const c = map.getCenter();
      setMapCenter(c.lng, c.lat);
    };
    const onUserInteract = () => {
      if (followAgentRef.current) {
        setFollowAgent(false);
      }
    };
    map.on("moveend", onMoveEnd);
    map.on("dragstart", onUserInteract);

    mapRef.current = map;
    overlayRef.current = overlay;

    return () => {
      map.off("moveend", onMoveEnd);
      map.off("dragstart", onUserInteract);
      overlay.finalize();
      map.remove();
      mapRef.current = null;
      overlayRef.current = null;
    };
  }, [setMapCenter, setFollowAgent]);

  // Respond to camera jump & smooth place-search flight requests
  useEffect(() => {
    const map = mapRef.current;
    if (!map || !cameraJumpTarget) return;
    map.stop();
    const easeInOutCubic = (t: number) =>
      t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;
    if (cameraJumpTarget.smooth) {
      map.flyTo({
        center: [cameraJumpTarget.lon, cameraJumpTarget.lat],
        zoom: cameraJumpTarget.zoom,
        curve: 1.45,
        speed: 1.05,
        minZoom: 3,
        maxDuration: 2600,
        essential: true,
        easing: easeInOutCubic,
      });
    } else {
      map.flyTo({
        center: [cameraJumpTarget.lon, cameraJumpTarget.lat],
        zoom: cameraJumpTarget.zoom,
        duration: 950,
        essential: true,
        easing: easeInOutCubic,
      });
    }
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
      } else if (editorTool === "brush_demand") {
        void placeDemandBrushAt(lon, lat);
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
    simResult,
    setSelectedBbox,
    setDraftBbox,
    setSelectionMode,
    setHoverInfo,
    addDraftWaypoint,
    placeDepotAt,
    placeDemandBrushAt,
    computeIsochroneAt,
    runSelectLinkAt,
  ]);

  // Build non-trip deck.gl GPU layers ONLY when static/structural state or the 15-min congestion bin changes
  useEffect(() => {
    const beforeTrips: Layer[] = [];
    const afterTrips: Layer[] = [];
    const origin = activeCityOrigin;

    if (activeCity && origin) {
      if (layers.water && activeCity.water_bodies.length > 0) {
        beforeTrips.push(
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
        beforeTrips.push(
          new PolygonLayer<H3ZoneSummary>({
            id: "h3-demand-hexes",
            data: simResult.patterns.zones,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            extruded: true,
            wireframe: false,
            pickable: true,
            onHover: (info) => {
              if (info.object) {
                const z = info.object;
                const total = z.residents + z.jobs;
                const jobPct = total > 0 ? Math.round((z.jobs / total) * 100) : 0;
                const role =
                  jobPct >= 62
                    ? "Employment Hub"
                    : jobPct <= 38
                      ? "Residential District"
                      : "Mixed-Use Zone";
                setHoveredEntity({
                  title: role,
                  subtitle: `${z.residents.toLocaleString()} residents · ${z.jobs.toLocaleString()} jobs`,
                  detail: `${100 - jobPct}% Housing / ${jobPct}% Jobs`,
                  x: info.x,
                  y: info.y,
                });
              } else {
                setHoveredEntity(null);
              }
            },
            getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y]),
            getElevation: (d) => {
              const v =
                h3Metric === "residents"
                  ? d.residents
                  : h3Metric === "jobs"
                    ? d.jobs
                    : d.residents + d.jobs;
              return (v / h3MaxVal) * 290;
            },
            getFillColor: (d) => {
              if (h3Metric === "balance") {
                const total = Math.max(1, d.residents + d.jobs);
                const jobShare = d.jobs / total;
                const intensity = Math.min(1, total / h3MaxVal);
                const alpha = Math.round(110 + 95 * intensity);
                if (jobShare < 0.5) {
                  // Amber (Residential) -> Slate (Balanced)
                  const k = jobShare * 2;
                  return [
                    Math.round(245 + (148 - 245) * k),
                    Math.round(158 + (163 - 158) * k),
                    Math.round(11 + (184 - 11) * k),
                    alpha,
                  ];
                }
                // Slate (Balanced) -> Cyan (Jobs / CBD)
                const k = (jobShare - 0.5) * 2;
                return [
                  Math.round(148 + (6 - 148) * k),
                  Math.round(163 + (182 - 163) * k),
                  Math.round(184 + (212 - 184) * k),
                  alpha,
                ];
              }
              const v = h3Metric === "residents" ? d.residents : d.jobs;
              const t = Math.min(1, v / h3MaxVal);
              if (h3Metric === "residents") {
                return [
                  Math.round(30 + 30 * t),
                  Math.round(110 + 115 * t),
                  Math.round(180 + 75 * t),
                  140,
                ];
              }
              return [
                Math.round(190 + 65 * t),
                Math.round(70 + 120 * (1 - t)),
                Math.round(40 + 40 * t),
                150,
              ];
            },
            updateTriggers: {
              getElevation: [h3Metric, h3MaxVal],
              getFillColor: [h3Metric, h3MaxVal],
            },
          }),
        );
      }

      if (demandBrushes.length > 0) {
        afterTrips.push(
          new ScatterplotLayer<DemandBrushEntry>({
            id: "demand-brush-zones",
            data: demandBrushes,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            pickable: true,
            onHover: (info) => {
              if (info.object) {
                const b = info.object;
                setHoveredEntity({
                  title: b.label,
                  subtitle: `Radius ${Math.round(b.brush.radius_m)} m · ${b.kind}`,
                  detail: "Re-run 24h Sim or Optimize to apply demand shift",
                  x: info.x,
                  y: info.y,
                });
              } else {
                setHoveredEntity(null);
              }
            },
            getPosition: (d) => [d.brush.center.x, d.brush.center.y, 14],
            getRadius: (d) => d.brush.radius_m,
            radiusUnits: "meters",
            stroked: true,
            filled: true,
            lineWidthMinPixels: 2.5,
            getFillColor: (d) =>
              d.kind === "residents"
                ? [245, 158, 11, 48]
                : d.kind === "jobs"
                  ? [6, 182, 212, 48]
                  : [168, 85, 247, 48],
            getLineColor: (d) =>
              d.kind === "residents"
                ? [251, 191, 36, 235]
                : d.kind === "jobs"
                  ? [34, 211, 238, 235]
                  : [192, 132, 252, 235],
          }),
        );
      }

      if (layers.isochrone && isochroneResult && isochroneResult.hexes.length > 0) {
        beforeTrips.push(
          new PolygonLayer<IsochroneHex>({
            id: "isochrone-hexes",
            data: isochroneResult.hexes,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPolygon: (d) => d.ring_xy.map((p) => [p.x, p.y, 1.5]),
            getFillColor: (d) =>
              d.band === 0
                ? [16, 185, 129, 68]
                : d.band === 1
                  ? [245, 158, 11, 52]
                  : [244, 63, 94, 40],
            getLineColor: (d) =>
              d.band === 0
                ? [52, 211, 153, 145]
                : d.band === 1
                  ? [251, 191, 36, 120]
                  : [251, 113, 133, 95],
            lineWidthMinPixels: 1,
            stroked: true,
            filled: true,
          }),
        );
        beforeTrips.push(
          new ScatterplotLayer({
            id: "isochrone-origin-pin",
            data: isochroneOriginData,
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
        // Stable `id: "city-roads"` preserves GPU path tessellation across 15-min congestion scrubs!
        beforeTrips.push(
          new PathLayer({
            id: "city-roads",
            data: binaryPathData,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            widthUnits: "meters",
            widthMinPixels: 1,
            widthMaxPixels: 9,
            capRounded: false,
            jointRounded: false,
            opacity: layers.xray ? 0.34 : 0.88,
            updateTriggers: {
              getColor: [colorMode, effectiveTimeBin, binaryPathData],
              getWidth: [colorMode, effectiveTimeBin, binaryPathData],
            },
          }),
        );
      }

      if (layers.desireLines && desireLinesTop80.length > 0) {
        afterTrips.push(
          new ArcLayer<DesireLine>({
            id: "demand-desire-lines",
            data: desireLinesTop80,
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
        const focusLineId = selectedLineId ?? hoveredLineId;
        if (surfaceLines.length > 0) {
          const surfaceOrder = new Map<number, number>();
          surfaceLines.forEach((l, idx) => surfaceOrder.set(l.id, idx));
          afterTrips.push(
            new PathLayer<TransitLineDto>({
              id: "transit-surface-lines",
              data: surfaceLines,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const l = info.object;
                  setHoveredLineId((prev) => (prev === l.id ? prev : l.id));
                  setHoveredEntity({
                    title: `${l.name} (${l.mode})`,
                    subtitle: `${l.length_km.toFixed(1)} km · ${l.stop_count} stops · ${Math.round(l.peak_headway_s / 60)}m headway`,
                    detail: `Max grade ${l.max_grade_pct.toFixed(1)}% · ${l.total_fleet} veh · Click for profile`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredLineId((prev) => (prev === null ? prev : null));
                  setHoveredEntity(null);
                }
              },
              onClick: (info) => {
                if (info.object) {
                  lastDeckClickTsRef.current = performance.now();
                  void selectLineForProfile(info.object.id);
                }
              },
              getPath: (d) => {
                const isFocused = focusLineId === d.id;
                const z = isFocused ? 10.5 : 7.0 + (surfaceOrder.get(d.id) ?? 0) * 0.06;
                return d.path_xy_depth.map(([x, y]): [number, number, number] => [x, y, z]);
              },
              getColor: (d) => [
                d.color[0],
                d.color[1],
                d.color[2],
                focusLineId === null
                  ? 242
                  : focusLineId === d.id
                    ? 255
                    : selectedLineId !== null
                      ? 110
                      : 145,
              ],
              getWidth: (d) => {
                const base = d.mode === "Tram" || d.mode === "Brt" ? 9 : 6;
                if (selectedLineId === d.id) return Math.max(13, base + 4);
                if (hoveredLineId === d.id) return base + 2.5;
                return base;
              },
              widthUnits: "meters",
              widthMinPixels: 2.5,
              widthMaxPixels: 14,
              capRounded: true,
              jointRounded: true,
              updateTriggers: {
                getPath: [focusLineId],
                getColor: [focusLineId, selectedLineId],
                getWidth: [selectedLineId, hoveredLineId],
              },
            }),
          );
        }

        if (metroLines.length > 0) {
          const metroOrder = new Map<number, number>();
          metroLines.forEach((l, idx) => metroOrder.set(l.id, idx));
          // True subterranean X-Ray: draw underground metro tunnels at genuine negative Z (-depth * 1.5)
          // BELOW the z=0 street grid (inserted before translucent roads when X-Ray is ON), with
          // vertical elevator/escalator shafts descending straight from street entrances (z=0) to platforms!
          const metroLayer = new PathLayer<TransitLineDto>({
            id: "transit-metro-lines",
            data: metroLines,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            pickable: true,
            onHover: (info) => {
              if (info.object) {
                const l = info.object;
                setHoveredLineId((prev) => (prev === l.id ? prev : l.id));
                setHoveredEntity({
                  title: `${l.name} (${l.mode})`,
                  subtitle: `${l.length_km.toFixed(1)} km · ${l.stop_count} stops · ${Math.round(l.peak_headway_s / 60)}m headway`,
                  detail: `Max depth -${l.max_depth_m.toFixed(0)}m · ${l.total_fleet} veh · Click for profile`,
                  x: info.x,
                  y: info.y,
                });
              } else {
                setHoveredLineId((prev) => (prev === null ? prev : null));
                setHoveredEntity(null);
              }
            },
            onClick: (info) => {
              if (info.object) {
                lastDeckClickTsRef.current = performance.now();
                void selectLineForProfile(info.object.id);
              }
            },
            getPath: (d) => {
              const isFocused = focusLineId === d.id;
              const topZ = isFocused ? 10.8 : 9.0 + (metroOrder.get(d.id) ?? 0) * 0.06;
              return d.path_xy_depth.map(
                ([x, y, depth]): [number, number, number] => [
                  x,
                  y,
                  layers.xray ? -Math.max(12, depth * 1.5) : topZ,
                ],
              );
            },
            getColor: (d) => [
              d.color[0],
              d.color[1],
              d.color[2],
              focusLineId === null
                ? 255
                : focusLineId === d.id
                  ? 255
                  : selectedLineId !== null
                    ? 120
                    : 150,
            ],
            getWidth: (d) =>
              selectedLineId === d.id ? 18 : hoveredLineId === d.id ? 15.5 : 13,
            widthUnits: "meters",
            widthMinPixels: 4,
            widthMaxPixels: 16,
            capRounded: true,
            jointRounded: true,
            updateTriggers: {
              getPath: [layers.xray, focusLineId],
              getColor: [focusLineId, selectedLineId],
              getWidth: [selectedLineId, hoveredLineId],
            },
          });

          if (layers.xray) {
            // Render subterranean tunnel + shafts BEFORE translucent z=0 roads for true underground depth!
            beforeTrips.unshift(metroLayer);
            if (metroStops.length > 0) {
              beforeTrips.unshift(
                new LineLayer<TransitStopDto>({
                  id: "transit-metro-xray-shafts",
                  data: metroStops,
                  coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
                  coordinateOrigin: origin,
                  getSourcePosition: (d) => [d.x, d.y, 2],
                  getTargetPosition: (d) => [d.x, d.y, -Math.max(12, d.depth_m * 1.5)],
                  getColor: [192, 132, 252, 235],
                  getWidth: 4,
                  widthUnits: "pixels",
                }),
              );
              // Crisp pickable surface-level street entrance rings at z=3 directly above each underground platform
              afterTrips.push(
                new ScatterplotLayer<TransitStopDto>({
                  id: "transit-metro-surface-portals",
                  data: metroStops,
                  coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
                  coordinateOrigin: origin,
                  pickable: true,
                  onHover: (info) => {
                    if (info.object) {
                      const s = info.object;
                      setHoveredEntity({
                        title: s.name,
                        subtitle: `Metro Entrance · Platform -${s.depth_m.toFixed(0)}m`,
                        detail: `Vertical access ${Math.round(s.vertical_access_s)}s · Click to inspect`,
                        x: info.x,
                        y: info.y,
                      });
                    } else {
                      setHoveredEntity(null);
                    }
                  },
                  onClick: (info) => {
                    if (info.object && editorTool === "inspect") {
                      lastDeckClickTsRef.current = performance.now();
                      inspectTransitStop(info.object);
                    }
                  },
                  getPosition: (d) => [d.x, d.y, 3],
                  getRadius: 24,
                  radiusMinPixels: 4.5,
                  radiusMaxPixels: 8,
                  getFillColor: [15, 23, 42, 185],
                  getLineColor: [244, 244, 245, 235],
                  lineWidthMinPixels: 1.5,
                  stroked: true,
                }),
              );
              // Render underground metro platform dots together with subterranean tunnels BEFORE z=0 roads
              // so translucent street layers never depth-occlude the platforms!
              beforeTrips.unshift(
                new ScatterplotLayer<TransitStopDto>({
                  id: "transit-metro-xray-platforms",
                  data: metroStops,
                  coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
                  coordinateOrigin: origin,
                  pickable: true,
                  onHover: (info) => {
                    if (info.object) {
                      const s = info.object;
                      setHoveredEntity({
                        title: s.name,
                        subtitle: `Metro Platform · Depth -${s.depth_m.toFixed(0)}m`,
                        detail: `Vertical access ${Math.round(s.vertical_access_s)}s · Click to inspect`,
                        x: info.x,
                        y: info.y,
                      });
                    } else {
                      setHoveredEntity(null);
                    }
                  },
                  onClick: (info) => {
                    if (info.object && editorTool === "inspect") {
                      lastDeckClickTsRef.current = performance.now();
                      inspectTransitStop(info.object);
                    }
                  },
                  getPosition: (d) => [d.x, d.y, -Math.max(12, d.depth_m * 1.5)],
                  getRadius: 34,
                  radiusMinPixels: 4,
                  radiusMaxPixels: 9,
                  getFillColor: [250, 250, 250, 240],
                  getLineColor: [139, 92, 246, 255],
                  lineWidthMinPixels: 2,
                  stroked: true,
                }),
              );
            }
          } else {
            afterTrips.push(metroLayer);
          }
        }

        const visibleSurfaceStops = layers.xray
          ? transitSnapshot.stops.filter((s) => s.mode !== "Metro")
          : transitSnapshot.stops;
        if (visibleSurfaceStops.length > 0) {
          afterTrips.push(
            new ScatterplotLayer<TransitStopDto>({
              id: "transit-stops",
              data: visibleSurfaceStops,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              pickable: true,
              onHover: (info) => {
                if (info.object) {
                  const s = info.object;
                  setHoveredEntity({
                    title: s.name,
                    subtitle: `${s.mode} Station${s.depth_m > 0.5 ? ` · Depth -${s.depth_m.toFixed(0)}m` : " · Street level"}`,
                    detail: `Vertical access ${Math.round(s.vertical_access_s)}s · Click to inspect`,
                    x: info.x,
                    y: info.y,
                  });
                } else {
                  setHoveredEntity(null);
                }
              },
              onClick: (info) => {
                if (info.object && editorTool === "inspect") {
                  lastDeckClickTsRef.current = performance.now();
                  inspectTransitStop(info.object);
                }
              },
              getPosition: (d) => [d.x, d.y, 11],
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
              updateTriggers: {
                getPosition: [layers.xray],
              },
            }),
          );
        }

        if (transitSnapshot.depots.length > 0) {
          afterTrips.push(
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

      if (cordonEnabled && cordonRadiusM >= 100) {
        beforeTrips.push(
          new ScatterplotLayer({
            id: "congestion-cordon-ring",
            data: [{ x: 0, y: 0, r: cordonRadiusM, toll: cordonTollUsd }],
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d) => [d.x, d.y, 10],
            getRadius: (d) => d.r,
            radiusUnits: "meters",
            stroked: true,
            filled: true,
            lineWidthMinPixels: 3,
            getFillColor: [244, 63, 94, 28],
            getLineColor: [251, 113, 133, 225],
          }),
        );
      }

      if (isOptimizing && optPreviewLines.length > 0) {
        afterTrips.push(
          new PathLayer<PreviewLineDto>({
            id: "optimizer-live-preview",
            data: optPreviewLines,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPath: (d) => d.path_xy.map(([x, y]): [number, number, number] => [x, y, 16]),
            getColor: (d) => [d.color[0], d.color[1], d.color[2], 185],
            getWidth: (d) => (d.mode === "Metro" ? 15 : 9),
            widthUnits: "meters",
            widthMinPixels: 3,
            widthMaxPixels: 13,
            capRounded: true,
            jointRounded: true,
          }),
        );
      }

      if (selectLinkResult && selectLinkResult.bundle_edges.length > 0) {
        afterTrips.push(
          new LineLayer<SelectLinkEdgeDto>({
            id: "select-link-bundle",
            data: selectLinkResult.bundle_edges,
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getSourcePosition: (d) => [d.x0, d.y0, 15],
            getTargetPosition: (d) => [d.x1, d.y1, 15],
            getColor: (d) => [
              250,
              Math.round(204 - 110 * d.norm_flow),
              21,
              Math.round(130 + 125 * d.norm_flow),
            ],
            getWidth: (d) => 3 + d.norm_flow * 9,
            widthUnits: "pixels",
          }),
        );
        if (selectLinkResult.top_od_pairs.length > 0) {
          afterTrips.push(
            new ArcLayer<SelectLinkOdDto>({
              id: "select-link-od",
              data: selectLinkResult.top_od_pairs,
              coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
              coordinateOrigin: origin,
              getSourcePosition: (d) => [d.from_xy[0], d.from_xy[1], 18],
              getTargetPosition: (d) => [d.to_xy[0], d.to_xy[1], 18],
              getSourceColor: [250, 204, 21, 215],
              getTargetColor: [34, 211, 238, 225],
              getWidth: 4,
              getHeight: 0.35,
              greatCircle: false,
            }),
          );
        }
        afterTrips.push(
          new ScatterplotLayer({
            id: "select-link-pin",
            data: [selectLinkResult.click_xy],
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d) => [d[0], d[1], 20],
            getRadius: 42,
            radiusMinPixels: 7,
            radiusMaxPixels: 14,
            getFillColor: [250, 204, 21, 245],
            getLineColor: [255, 255, 255, 255],
            lineWidthMinPixels: 3,
            stroked: true,
          }),
        );
      }

      if (inspectedStop) {
        afterTrips.push(
          new ScatterplotLayer({
            id: "inspected-stop-ring",
            data: [inspectedStop],
            coordinateSystem: COORDINATE_SYSTEM.METER_OFFSETS,
            coordinateOrigin: origin,
            getPosition: (d) => [d.x, d.y, 18],
            getRadius: 70,
            radiusMinPixels: 10,
            radiusMaxPixels: 22,
            getFillColor: [167, 139, 250, 75],
            getLineColor: [255, 255, 255, 255],
            lineWidthMinPixels: 3,
            stroked: true,
          }),
        );
      }

      if (layers.gateways && activeCity.gateways.length > 0) {
        afterTrips.push(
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

    if (bboxRingData) {
      afterTrips.push(
        new PolygonLayer({
          id: "selection-bbox",
          data: bboxRingData,
          getPolygon: (d) => d.polygon,
          getFillColor: draftBbox ? [56, 189, 248, 45] : [56, 189, 248, 18],
          getLineColor: [56, 189, 248, 235],
          lineWidthMinPixels: 2,
          stroked: true,
          filled: true,
          updateTriggers: {
            getFillColor: [Boolean(draftBbox)],
          },
        }),
      );
    }

    if (draftWaypoints.length > 0) {
      if (draftPathData) {
        afterTrips.push(
          new PathLayer({
            id: "transit-draft-path",
            data: draftPathData,
            getPath: (d) => d.path,
            getColor: [56, 189, 248, 235],
            getWidth: 5,
            widthUnits: "pixels",
            capRounded: true,
            jointRounded: true,
          }),
        );
      }
      afterTrips.push(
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

    baseLayersBeforeTripsRef.current = beforeTrips;
    baseLayersAfterTripsRef.current = afterTrips;
    pushDeckLayers(liveTimeRef.current);
  }, [
    activeCity,
    activeCityOrigin,
    binaryPathData,
    binaryTripsData,
    simResult,
    desireLinesTop80,
    surfaceLines,
    metroLines,
    metroStops,
    isochroneOriginData,
    bboxRingData,
    draftPathData,
    effectiveTimeBin,
    h3Metric,
    h3MaxVal,
    maxDesireTrips,
    colorMode,
    layers,
    draftBbox,
    transitSnapshot,
    selectedLineId,
    hoveredLineId,
    isochroneResult,
    demandBrushes,
    isOptimizing,
    optPreviewLines,
    cordonEnabled,
    cordonRadiusM,
    cordonTollUsd,
    selectLinkResult,
    inspectedStop,
    followedSlot,
    followedPath,
    editorTool,
    draftWaypoints,
    selectLineForProfile,
    inspectTransitStop,
    setHoveredEntity,
    pushDeckLayers,
  ]);

  return <div ref={containerRef} className="w-full h-full" />;
}
