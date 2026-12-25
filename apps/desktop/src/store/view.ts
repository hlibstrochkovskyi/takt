import type { BBox, ElevationSample, H3MetricMode, RoadColorMode } from "../ipc/types";
import { squareAround } from "../utils/bbox";
import type { Slice } from "./appStore";

export interface LayerVisibility {
  roads: boolean;
  buildings3d: boolean;
  gateways: boolean;
  water: boolean;
  xray: boolean;
  agents: boolean;
  h3Hexes: boolean;
  desireLines: boolean;
  transit: boolean;
  isochrone: boolean;
}

export interface HoverInfo extends ElevationSample {
  lon: number;
  lat: number;
}

/** Text next to the pointer. */
export interface HoveredEntity {
  title: string;
  subtitle: string;
  detail?: string;
  x: number;
  y: number;
}

export interface CameraTarget {
  lon: number;
  lat: number;
  zoom: number;
  /** Makes two requests for the same place different. */
  nonce: number;
  smooth?: boolean;
}

/** What the map and the panels show, independent of the city. */
export interface ViewSlice {
  error: string | null;
  leftPanelOpen: boolean;
  rightPanelOpen: boolean;
  colorMode: RoadColorMode;
  layers: LayerVisibility;
  h3Metric: H3MetricMode;
  simTimeSec: number;
  playbackSpeed: number;
  mapCenter: { lon: number; lat: number };
  cameraJumpTarget: CameraTarget | null;
  hoverInfo: HoverInfo | null;
  hoveredEntity: HoveredEntity | null;
  selectionMode: boolean;
  selectedBbox: BBox | null;
  /** The box while the user drags it. */
  draftBbox: BBox | null;

  clearError: () => void;
  setLeftPanelOpen: (open: boolean) => void;
  setRightPanelOpen: (open: boolean) => void;
  setColorMode: (mode: RoadColorMode) => void;
  toggleLayer: (key: keyof LayerVisibility) => void;
  toggleDemandView: () => void;
  setH3Metric: (metric: H3MetricMode) => void;
  setSimTimeSec: (seconds: number) => void;
  setIsPlaying: (playing: boolean) => void;
  setPlaybackSpeed: (speed: number) => void;
  setMapCenter: (lon: number, lat: number) => void;
  jumpTo: (lon: number, lat: number, zoom?: number) => void;
  flyToPlace: (lon: number, lat: number, zoom: number, label?: string) => void;
  setHoverInfo: (info: HoverInfo | null) => void;
  setHoveredEntity: (entity: HoveredEntity | null) => void;
  setSelectionMode: (active: boolean) => void;
  setSelectedBbox: (bbox: BBox | null) => void;
  setDraftBbox: (bbox: BBox | null) => void;
  selectCurrentViewportBox: (halfKm?: number) => void;
}

const DAY_S = 86_400;

export function timeOfDay(seconds: number): number {
  return ((seconds % DAY_S) + DAY_S) % DAY_S;
}

export const viewSlice: Slice<ViewSlice> = (set) => ({
  error: null,
  leftPanelOpen: true,
  rightPanelOpen: true,
  colorMode: "roadClass",
  layers: {
    roads: true,
    buildings3d: true,
    gateways: true,
    water: true,
    xray: false,
    agents: true,
    h3Hexes: false,
    desireLines: false,
    transit: true,
    isochrone: true,
  },
  h3Metric: "balance",
  simTimeSec: 8 * 3600,
  playbackSpeed: 120,
  mapCenter: { lon: 14.42076, lat: 50.08804 },
  cameraJumpTarget: null,
  hoverInfo: null,
  hoveredEntity: null,
  selectionMode: false,
  selectedBbox: null,
  draftBbox: null,

  clearError: () => set({ error: null }),
  setLeftPanelOpen: (leftPanelOpen) => set({ leftPanelOpen }),
  setRightPanelOpen: (rightPanelOpen) => set({ rightPanelOpen }),
  setColorMode: (colorMode) => set({ colorMode }),
  toggleLayer: (key) => set((s) => ({ layers: { ...s.layers, [key]: !s.layers[key] } })),
  toggleDemandView: () =>
    set((s) => {
      const shown = s.layers.h3Hexes && s.layers.desireLines && s.h3Metric === "balance";
      return {
        h3Metric: "balance",
        layers: { ...s.layers, h3Hexes: !shown, desireLines: !shown },
      };
    }),
  setH3Metric: (h3Metric) => set({ h3Metric }),
  setSimTimeSec: (seconds) => set({ simTimeSec: timeOfDay(seconds) }),
  setIsPlaying: (isPlaying) => set({ isPlaying }),
  setPlaybackSpeed: (playbackSpeed) => set({ playbackSpeed }),
  setMapCenter: (lon, lat) => set({ mapCenter: { lon, lat } }),
  jumpTo: (lon, lat, zoom = 13) =>
    set({ cameraJumpTarget: { lon, lat, zoom, nonce: Date.now() } }),
  flyToPlace: (lon, lat, zoom, label) =>
    set((s) => ({
      followAgent: false,
      cameraJumpTarget: { lon, lat, zoom, nonce: Date.now(), smooth: true },
      // The place names the next import, unless the user already typed a name.
      cityNameInput: !s.cityNameManual && label ? label : s.cityNameInput,
    })),
  setHoverInfo: (hoverInfo) => set({ hoverInfo }),
  setHoveredEntity: (hoveredEntity) => set({ hoveredEntity }),
  setSelectionMode: (active) =>
    set((s) => ({ selectionMode: active, editorTool: active ? "inspect" : s.editorTool })),
  setSelectedBbox: (selectedBbox) => set({ selectedBbox }),
  setDraftBbox: (draftBbox) => set({ draftBbox }),
  selectCurrentViewportBox: (halfKm = 1) =>
    set((s) => ({
      selectedBbox: squareAround(s.mapCenter, halfKm),
      draftBbox: null,
      selectionMode: false,
      error: null,
    })),
});
