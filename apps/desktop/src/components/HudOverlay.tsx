import { useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import {
  Activity,
  AlertTriangle,
  BoxSelect,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Coins,
  Compass,
  Crosshair,
  Database,
  Download,
  Eye,
  FileDown,
  FileUp,
  GitCompare,
  Info,
  Layers,
  Lock,
  MapPin,
  Mountain,
  Navigation,
  Paintbrush,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Pin,
  Play,
  Route,
  Sparkles,
  TrainFront,
  Trash2,
  Undo2,
  Unlock,
  Users,
  Warehouse,
  X,
  Zap,
} from "lucide-react";
import type { DemandBrushKind, EditorTool, TransitMode } from "../ipc/types";
import { estimateBboxAreaKm2, useAppStore } from "../store/appStore";
import { CrossSectionPanel } from "./CrossSectionPanel";
import { OptimizerDock } from "./OptimizerDock";
import { TimelineDock } from "./TimelineDock";

function formatUsdM(val: number, decimals = 1, showPlus = false): string {
  const abs = Math.abs(val).toFixed(decimals);
  if (val < -1e-6) return `-$${abs}M`;
  if (showPlus && val > 1e-6) return `+$${abs}M`;
  return `$${abs}M`;
}

const QUICK_CITIES = [
  { name: "Prague", lon: 14.42076, lat: 50.08804 },
  { name: "Zurich", lon: 8.54169, lat: 47.37688 },
  { name: "Warsaw", lon: 21.01223, lat: 52.22968 },
  { name: "San Francisco", lon: -122.4194, lat: 37.7749 },
  { name: "Tokyo", lon: 139.7528, lat: 35.6852 },
];

function HourlyTrafficChart({
  departures,
  speeds,
}: {
  departures: number[];
  speeds: number[];
}) {
  const maxDep = Math.max(1, ...departures);
  const activeSpeeds = speeds.filter((s, i) => s > 0 && (departures[i] ?? 0) > 0);
  const maxSpd = Math.max(10, ...activeSpeeds);
  const w = 236;
  const h = 64;
  const barW = w / 24 - 1.5;

  // Build contiguous polyline segments ONLY across hours with actual traffic (never plot 0 km/h at night!)
  const speedSegments: string[] = [];
  let currentSeg: string[] = [];
  for (let i = 0; i < speeds.length; i++) {
    const s = speeds[i] ?? 0;
    const dep = departures[i] ?? 0;
    if (s > 0 && dep > 0) {
      const x = (i + 0.5) * (w / 24);
      const y = h - 4 - (s / maxSpd) * (h - 10);
      currentSeg.push(`${x.toFixed(1)},${y.toFixed(1)}`);
    } else if (currentSeg.length > 0) {
      speedSegments.push(currentSeg.join(" "));
      currentSeg = [];
    }
  }
  if (currentSeg.length > 0) {
    speedSegments.push(currentSeg.join(" "));
  }

  return (
    <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-2">
      <div className="mb-1 flex items-center justify-between text-[10px] text-zinc-400">
        <span>24h Departures (bars) &amp; Speed (line)</span>
        <span className="font-mono text-sky-300">max {maxSpd.toFixed(0)} km/h</span>
      </div>
      <svg viewBox={`0 0 ${w} ${h}`} className="w-full h-16 overflow-visible">
        {departures.map((d, i) => {
          const bh = (d / maxDep) * (h - 8);
          return (
            <rect
              key={i}
              x={i * (w / 24)}
              y={h - 2 - bh}
              width={barW}
              height={bh}
              rx={1}
              fill="rgba(56, 189, 248, 0.35)"
            />
          );
        })}
        {speedSegments.map((pts, idx) => (
          <polyline
            key={idx}
            fill="none"
            stroke="#fbbf24"
            strokeWidth={1.6}
            strokeLinecap="round"
            strokeLinejoin="round"
            points={pts}
          />
        ))}
      </svg>
      <div className="flex justify-between font-mono text-[9px] text-zinc-500">
        <span>00h</span>
        <span>06h</span>
        <span>12h</span>
        <span>18h</span>
        <span>23h</span>
      </div>
    </div>
  );
}

export function HudOverlay() {
  const {
    cachedCities,
    activeCity,
    simResult,
    simStale,
    isSimulating,
    simProgress,
    simPopulation,
    simIters,
    maxVisualTrips,
    baselineEdgeLoads,
    demandBrushes,
    demandBrushKind,
    demandBrushRadiusM,
    demandBrushIntensity,
    selectLinkResult,
    inspectedStop,
    inspectedAgent,
    followAgent,
    h3Metric,
    editorTool,
    draftWaypoints,
    draftDedicatedLane,
    draftTspEnabled,
    draftLocked,
    depotMode,
    transitSnapshot,
    selectedLineId,
    isochroneMode,
    isochroneResult,
    gtfsStatusMessage,
    econParams,
    economicsSummary,
    optimizerOpen,
    pinnedBaselineName,
    scenarioDiff,
    isBrowserPreview,
    leftPanelOpen,
    rightPanelOpen,
    draftBbox,
    hoveredEntity,
    selectionMode,
    selectedBbox,
    cityNameInput,
    fetchDem,
    includeBuildings,
    isIngesting,
    ingestProgress,
    error,
    colorMode,
    layers,
    hoverInfo,
    setEditorTool,
    undoDraftWaypoint,
    clearDraftWaypoints,
    setDraftDedicatedLane,
    setDraftTspEnabled,
    setDraftLocked,
    setDepotMode,
    commitDraftLine,
    toggleLineLock,
    updateLineHeadway,
    toggleLineDedicated,
    removeTransitLine,
    removeDepot,
    clearTransitNetwork,
    importGtfs,
    selectLineForProfile,
    setIsochroneMode,
    clearIsochrone,
    setOptimizerOpen,
    pinCurrentAsBaselineA,
    clearBaselineA,
    setSelectionMode,
    setCityNameInput,
    setFetchDem,
    setIncludeBuildings,
    loadInstantDemoCity,
    selectCurrentViewportBox,
    setLeftPanelOpen,
    setRightPanelOpen,
    runOverpassIngest,
    runPbfIngest,
    cancelCurrentIngest,
    run24hSimulation,
    cancelCurrentSimulation,
    setSimPopulation,
    setSimIters,
    setMaxVisualTrips,
    setH3Metric,
    toggleDemandView,
    setDemandBrushKind,
    setDemandBrushRadiusM,
    setDemandBrushIntensity,
    clearAllDemandBrushes,
    clearSelectLink,
    buildLineFromSelectLink,
    inspectTransitStop,
    selectAgentLeg,
    clearInspectedAgent,
    setFollowAgent,
    setIsochroneDepS,
    computeIsochroneAt,
    exportCaseStudyReport,
    loadCachedCity,
    deleteCachedCity,
    setColorMode,
    toggleLayer,
    clearError,
    jumpTo,
  } = useAppStore(
    useShallow((s) => ({
      cachedCities: s.cachedCities,
      activeCity: s.activeCity,
      simResult: s.simResult,
      simStale: s.simStale,
      isSimulating: s.isSimulating,
      simProgress: s.simProgress,
      simPopulation: s.simPopulation,
      simIters: s.simIters,
      maxVisualTrips: s.maxVisualTrips,
      baselineEdgeLoads: s.baselineEdgeLoads,
      demandBrushes: s.demandBrushes,
      demandBrushKind: s.demandBrushKind,
      demandBrushRadiusM: s.demandBrushRadiusM,
      demandBrushIntensity: s.demandBrushIntensity,
      selectLinkResult: s.selectLinkResult,
      inspectedStop: s.inspectedStop,
      inspectedAgent: s.inspectedAgent,
      followAgent: s.followAgent,
      h3Metric: s.h3Metric,
      editorTool: s.editorTool,
      draftWaypoints: s.draftWaypoints,
      draftDedicatedLane: s.draftDedicatedLane,
      draftTspEnabled: s.draftTspEnabled,
      draftLocked: s.draftLocked,
      depotMode: s.depotMode,
      transitSnapshot: s.transitSnapshot,
      selectedLineId: s.selectedLineId,
      isochroneMode: s.isochroneMode,
      isochroneResult: s.isochroneResult,
      gtfsStatusMessage: s.gtfsStatusMessage,
      econParams: s.econParams,
      economicsSummary: s.economicsSummary,
      optimizerOpen: s.optimizerOpen,
      pinnedBaselineName: s.pinnedBaselineName,
      scenarioDiff: s.scenarioDiff,
      isBrowserPreview: s.isBrowserPreview,
      leftPanelOpen: s.leftPanelOpen,
      rightPanelOpen: s.rightPanelOpen,
      draftBbox: s.draftBbox,
      hoveredEntity: s.hoveredEntity,
      selectionMode: s.selectionMode,
      selectedBbox: s.selectedBbox,
      cityNameInput: s.cityNameInput,
      fetchDem: s.fetchDem,
      includeBuildings: s.includeBuildings,
      isIngesting: s.isIngesting,
      ingestProgress: s.ingestProgress,
      error: s.error,
      colorMode: s.colorMode,
      layers: s.layers,
      hoverInfo: s.hoverInfo,
      setEditorTool: s.setEditorTool,
      undoDraftWaypoint: s.undoDraftWaypoint,
      clearDraftWaypoints: s.clearDraftWaypoints,
      setDraftDedicatedLane: s.setDraftDedicatedLane,
      setDraftTspEnabled: s.setDraftTspEnabled,
      setDraftLocked: s.setDraftLocked,
      setDepotMode: s.setDepotMode,
      commitDraftLine: s.commitDraftLine,
      toggleLineLock: s.toggleLineLock,
      updateLineHeadway: s.updateLineHeadway,
      toggleLineDedicated: s.toggleLineDedicated,
      removeTransitLine: s.removeTransitLine,
      removeDepot: s.removeDepot,
      clearTransitNetwork: s.clearTransitNetwork,
      importGtfs: s.importGtfs,
      selectLineForProfile: s.selectLineForProfile,
      setIsochroneMode: s.setIsochroneMode,
      clearIsochrone: s.clearIsochrone,
      setOptimizerOpen: s.setOptimizerOpen,
      pinCurrentAsBaselineA: s.pinCurrentAsBaselineA,
      clearBaselineA: s.clearBaselineA,
      setSelectionMode: s.setSelectionMode,
      setCityNameInput: s.setCityNameInput,
      setFetchDem: s.setFetchDem,
      setIncludeBuildings: s.setIncludeBuildings,
      loadInstantDemoCity: s.loadInstantDemoCity,
      selectCurrentViewportBox: s.selectCurrentViewportBox,
      setLeftPanelOpen: s.setLeftPanelOpen,
      setRightPanelOpen: s.setRightPanelOpen,
      runOverpassIngest: s.runOverpassIngest,
      runPbfIngest: s.runPbfIngest,
      cancelCurrentIngest: s.cancelCurrentIngest,
      run24hSimulation: s.run24hSimulation,
      cancelCurrentSimulation: s.cancelCurrentSimulation,
      setSimPopulation: s.setSimPopulation,
      setSimIters: s.setSimIters,
      setMaxVisualTrips: s.setMaxVisualTrips,
      setH3Metric: s.setH3Metric,
      toggleDemandView: s.toggleDemandView,
      setDemandBrushKind: s.setDemandBrushKind,
      setDemandBrushRadiusM: s.setDemandBrushRadiusM,
      setDemandBrushIntensity: s.setDemandBrushIntensity,
      clearAllDemandBrushes: s.clearAllDemandBrushes,
      clearSelectLink: s.clearSelectLink,
      buildLineFromSelectLink: s.buildLineFromSelectLink,
      inspectTransitStop: s.inspectTransitStop,
      selectAgentLeg: s.selectAgentLeg,
      clearInspectedAgent: s.clearInspectedAgent,
      setFollowAgent: s.setFollowAgent,
      setIsochroneDepS: s.setIsochroneDepS,
      computeIsochroneAt: s.computeIsochroneAt,
      exportCaseStudyReport: s.exportCaseStudyReport,
      loadCachedCity: s.loadCachedCity,
      deleteCachedCity: s.deleteCachedCity,
      setColorMode: s.setColorMode,
      toggleLayer: s.toggleLayer,
      clearError: s.clearError,
      jumpTo: s.jumpTo,
    })),
  );

  const [ingestionExpanded, setIngestionExpanded] = useState(false);
  useEffect(() => {
    if (activeCity) {
      setIngestionExpanded(false);
    }
  }, [activeCity?.meta.id]);
  const showIngestionBody = !activeCity || ingestionExpanded || isIngesting || selectionMode;
  const activeBoxForArea = draftBbox ?? selectedBbox;
  const selectedAreaKm2 = activeBoxForArea ? estimateBboxAreaKm2(activeBoxForArea) : 0;

  return (
    <div className="pointer-events-none fixed inset-0 z-10 flex flex-col justify-between p-3">
      {/* Floating Map Entity Hover Tooltip */}
      {hoveredEntity && (
        <div
          className="pointer-events-none fixed z-30 max-w-xs rounded-lg border border-zinc-700/90 bg-zinc-950/95 px-2.5 py-1.5 text-[11px] shadow-2xl backdrop-blur-md"
          style={{
            left: Math.min(hoveredEntity.x + 14, window.innerWidth - 260),
            top: Math.max(56, hoveredEntity.y - 12),
          }}
        >
          <div className="font-semibold text-zinc-100">{hoveredEntity.title}</div>
          <div className="font-mono text-[10px] text-sky-300">{hoveredEntity.subtitle}</div>
          {hoveredEntity.detail && (
            <div className="mt-0.5 text-[10px] text-zinc-400">{hoveredEntity.detail}</div>
          )}
        </div>
      )}

      {/* Top Bar — gracefully wraps on narrow/tiled windows so right-side actions never clip */}
      <div className="flex flex-wrap items-center justify-between gap-1.5">
        <div className="pointer-events-auto flex items-center gap-2 rounded-xl border border-zinc-800/90 bg-zinc-950/88 px-2.5 py-1.5 backdrop-blur-md shadow-xl min-w-0">
          <button
            onClick={() => setLeftPanelOpen(!leftPanelOpen)}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-white transition-colors"
            title={leftPanelOpen ? "Collapse left panel" : "Expand left panel"}
          >
            {leftPanelOpen ? (
              <PanelLeftClose className="h-4 w-4" />
            ) : (
              <PanelLeftOpen className="h-4 w-4" />
            )}
          </button>
          <Route className="h-4 w-4 shrink-0 text-sky-400" />
          <span className="text-xs font-bold tracking-wider text-zinc-100 uppercase whitespace-nowrap">
            Takt
          </span>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-mono text-emerald-400">
            v2.0
          </span>
          {activeCity && (
            <span className="ml-1 truncate border-l border-zinc-800 pl-2 text-xs text-sky-300 font-medium max-w-44">
              {activeCity.meta.name}
            </span>
          )}
        </div>

        {/* Interactive Transit & Isochrone Tool Rail (when city is loaded) */}
        {activeCity && (
          <div className="pointer-events-auto flex items-center gap-0.5 rounded-xl border border-zinc-800/90 bg-zinc-950/90 px-1.5 py-1.5 backdrop-blur-md shadow-xl">
            {(
              [
                ["inspect", "Inspect"],
                ["draw_metro", "Metro"],
                ["draw_tram", "Tram"],
                ["draw_brt", "BRT"],
                ["draw_bus", "Bus"],
                ["place_depot", "Depot"],
                ["brush_demand", "Brush"],
                ["isochrone", "Isochrone"],
              ] as [EditorTool, string][]
            ).map(([tool, label]) => (
              <button
                key={tool}
                onClick={() => setEditorTool(tool)}
                className={`rounded-lg px-2 py-1 text-[11px] font-medium transition-colors whitespace-nowrap ${
                  editorTool === tool
                    ? tool === "draw_metro"
                      ? "bg-violet-500 text-white"
                      : tool === "draw_tram"
                        ? "bg-rose-500 text-white"
                        : tool === "draw_brt"
                          ? "bg-amber-500 text-zinc-950"
                          : tool === "draw_bus"
                            ? "bg-sky-500 text-zinc-950"
                            : tool === "brush_demand"
                              ? "bg-cyan-400 text-zinc-950"
                              : tool === "isochrone"
                                ? "bg-emerald-500 text-zinc-950"
                                : "bg-zinc-200 text-zinc-950"
                    : "text-zinc-300 hover:bg-zinc-800 hover:text-white"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        <div className="pointer-events-auto flex items-center gap-1.5 rounded-xl border border-zinc-800/90 bg-zinc-950/88 px-2 py-1.5 backdrop-blur-md shadow-xl shrink-0">
          <button
            onClick={() => {
              const next = !selectionMode;
              setSelectionMode(next);
              if (next) {
                setLeftPanelOpen(true);
                setIngestionExpanded(true);
              }
            }}
            className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition-colors whitespace-nowrap ${
              selectionMode
                ? "bg-sky-500 text-zinc-950"
                : "bg-zinc-800/90 text-zinc-200 hover:bg-zinc-700"
            }`}
            title="Drag a bounding box on the map (Esc to cancel)"
          >
            <BoxSelect className="h-3.5 w-3.5" />
            {selectionMode ? "Drag Box..." : "Select Zone"}
          </button>
          <button
            onClick={() => toggleLayer("xray")}
            className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition-colors whitespace-nowrap ${
              layers.xray
                ? "bg-violet-500 text-white"
                : "bg-zinc-800/90 text-zinc-200 hover:bg-zinc-700"
            }`}
            title="Toggle translucent surface X-Ray mode (Shortcut: X)"
          >
            <Eye className="h-3.5 w-3.5" />
            X-Ray
          </button>
          {activeCity && (
            <>
              <button
                disabled={!simResult}
                onClick={toggleDemandView}
                className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition-colors disabled:opacity-35 whitespace-nowrap ${
                  layers.h3Hexes && layers.desireLines && h3Metric === "balance"
                    ? "bg-amber-500 text-zinc-950"
                    : "bg-zinc-800/90 text-amber-200 hover:bg-zinc-700"
                }`}
                title="1-click Demand View: 3D Housing vs Jobs towers + OD desire arcs"
              >
                <Users className="h-3.5 w-3.5" />
                Demand
              </button>
              <button
                onClick={() => {
                  setRightPanelOpen(true);
                  setOptimizerOpen(!optimizerOpen);
                }}
                className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-semibold transition-colors whitespace-nowrap ${
                  optimizerOpen
                    ? "bg-violet-600 text-white ring-1 ring-violet-400/80"
                    : "bg-zinc-800/90 text-violet-300 hover:bg-violet-600/30 hover:text-white"
                }`}
                title="Toggle Lock & Optimize Pareto studio"
              >
                <Sparkles className="h-3.5 w-3.5" />
                Optimize
              </button>
              <button
                disabled={!simResult}
                onClick={() => void exportCaseStudyReport()}
                className="flex items-center gap-1 rounded-lg bg-zinc-800/90 px-2 py-1 text-xs font-medium text-sky-200 hover:bg-zinc-700 disabled:opacity-35 whitespace-nowrap"
                title="Export self-contained Takt Case Study HTML report"
              >
                <FileDown className="h-3.5 w-3.5" />
                Report
              </button>
              {pinnedBaselineName ? (
                <div className="flex items-center rounded-lg bg-emerald-500/25 border border-emerald-500/50 text-emerald-200 whitespace-nowrap">
                  <button
                    onClick={() => {
                      setRightPanelOpen(true);
                      setOptimizerOpen(false);
                      if (baselineEdgeLoads && simResult) {
                        setColorMode(colorMode === "delta" ? "congestion" : "delta");
                      }
                    }}
                    className="flex items-center gap-1 px-2 py-1 text-xs font-medium hover:text-white transition-colors"
                    title={`Baseline "${pinnedBaselineName}" pinned · Click to toggle Δ A/B traffic view`}
                  >
                    <Pin className="h-3.5 w-3.5" />
                    A Pinned
                  </button>
                  <button
                    onClick={() => void clearBaselineA()}
                    className="border-l border-emerald-500/40 px-1.5 py-1 text-emerald-300/80 hover:bg-emerald-500/30 hover:text-white rounded-r-lg"
                    title={`Unpin Scenario A (${pinnedBaselineName})`}
                  >
                    <X className="h-3 w-3" />
                  </button>
                </div>
              ) : (
                <button
                  disabled={!simResult}
                  onClick={() => void pinCurrentAsBaselineA()}
                  className="flex items-center gap-1 rounded-lg bg-zinc-800/90 px-2 py-1 text-xs font-medium text-zinc-200 hover:bg-zinc-700 transition-colors disabled:opacity-35 whitespace-nowrap"
                  title="Pin current 24h simulation as Scenario A for A/B diff"
                >
                  <Pin className="h-3.5 w-3.5" />
                  Pin A
                </button>
              )}
            </>
          )}
          <button
            onClick={() => setRightPanelOpen(!rightPanelOpen)}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-white transition-colors"
            title={rightPanelOpen ? "Collapse right panel" : "Expand right panel"}
          >
            {rightPanelOpen ? (
              <PanelRightClose className="h-4 w-4" />
            ) : (
              <PanelRightOpen className="h-4 w-4" />
            )}
          </button>
        </div>
      </div>

      {/* Global Floating Status / Error Toast (always visible above map, never hidden under scroll!) */}
      {(error || isBrowserPreview) && (
        <div className="mt-2 flex flex-col items-center gap-1.5">
          {isBrowserPreview && (
            <div className="pointer-events-auto flex items-center gap-2 rounded-xl border border-sky-500/40 bg-zinc-950/92 px-3.5 py-1.5 text-xs text-sky-200 backdrop-blur-md shadow-xl">
              <Info className="h-3.5 w-3.5 shrink-0 text-sky-400" />
              <span>
                Browser UI preview mode — launch via{" "}
                <code className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-[11px] text-emerald-300">
                  npm run tauri dev
                </code>{" "}
                for the native Rust simulation engine.
              </span>
            </div>
          )}
          {error && (
            <div className="pointer-events-auto flex max-w-xl items-start gap-2 rounded-xl border border-rose-500/50 bg-rose-950/92 px-3.5 py-2 text-xs text-rose-100 backdrop-blur-md shadow-2xl">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
              <span className="break-words">{error}</span>
              <button
                onClick={clearError}
                className="ml-2 rounded p-0.5 text-rose-300 hover:bg-rose-900 hover:text-white shrink-0"
                title="Dismiss (Esc)"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          )}
        </div>
      )}

      {/* Active Drafting / Depot / Isochrone Floating Contextual Bar */}
      {activeCity && editorTool !== "inspect" && (
        <div className="mt-2 flex justify-center">
          <div className="pointer-events-auto flex items-center gap-2.5 rounded-xl border border-sky-500/40 bg-zinc-950/92 px-3 py-1.5 text-xs backdrop-blur-md shadow-xl">
            {editorTool.startsWith("draw_") && (
              <>
                <TrainFront className="h-3.5 w-3.5 text-sky-400" />
                <span className="text-zinc-200 font-medium">
                  Click map to place stops ({draftWaypoints.length} pts)
                </span>
                <span className="hidden xl:inline font-mono text-[10px] text-zinc-500">
                  Enter: build · Backspace: undo · Esc: exit
                </span>
                {(editorTool === "draw_tram" || editorTool === "draw_brt") && (
                  <label className="flex items-center gap-1 text-[11px] text-zinc-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={editorTool === "draw_brt" || draftDedicatedLane}
                      disabled={editorTool === "draw_brt"}
                      onChange={(e) => setDraftDedicatedLane(e.target.checked)}
                      className="accent-amber-400"
                    />
                    Dedicated Lane
                  </label>
                )}
                {(editorTool === "draw_tram" || editorTool === "draw_brt") && (
                  <label className="flex items-center gap-1 text-[11px] text-zinc-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={draftTspEnabled}
                      onChange={(e) => setDraftTspEnabled(e.target.checked)}
                      className="accent-emerald-400"
                    />
                    TSP
                  </label>
                )}
                <label className="flex items-center gap-1 text-[11px] text-zinc-300 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={draftLocked}
                    onChange={(e) => setDraftLocked(e.target.checked)}
                    className="accent-violet-400"
                  />
                  Lock
                </label>
                <button
                  disabled={draftWaypoints.length === 0}
                  onClick={undoDraftWaypoint}
                  className="rounded bg-zinc-800 p-1 text-zinc-300 hover:bg-zinc-700 disabled:opacity-35"
                  title="Undo last waypoint"
                >
                  <Undo2 className="h-3.5 w-3.5" />
                </button>
                <button
                  disabled={draftWaypoints.length < 2}
                  onClick={() => void commitDraftLine()}
                  className="rounded-lg bg-emerald-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-35"
                >
                  Build Line
                </button>
                <button
                  onClick={() => {
                    clearDraftWaypoints();
                    setEditorTool("inspect");
                  }}
                  className="rounded p-1 text-zinc-400 hover:text-white"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </>
            )}

            {editorTool === "place_depot" && (
              <>
                <Warehouse className="h-3.5 w-3.5 text-violet-400" />
                <span className="text-zinc-200">Click map to place depot for:</span>
                {(["Metro", "Tram", "Brt", "Bus"] as TransitMode[]).map((m) => (
                  <button
                    key={m}
                    onClick={() => setDepotMode(m)}
                    className={`rounded px-2 py-0.5 text-[11px] font-medium ${
                      depotMode === m
                        ? "bg-violet-500 text-white"
                        : "bg-zinc-800 text-zinc-300 hover:bg-zinc-700"
                    }`}
                  >
                    {m === "Brt" ? "BRT" : m}
                  </button>
                ))}
                <button
                  onClick={() => setEditorTool("inspect")}
                  className="rounded p-1 text-zinc-400 hover:text-white"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </>
            )}

            {editorTool === "brush_demand" && (
              <>
                <Paintbrush className="h-3.5 w-3.5 text-cyan-400" />
                <span className="text-zinc-200">Click map to paint new demand:</span>
                {(
                  [
                    ["residents", "+Housing", "bg-amber-500 text-zinc-950"],
                    ["jobs", "+Jobs", "bg-cyan-400 text-zinc-950"],
                    ["mixed", "+Mixed", "bg-violet-500 text-white"],
                  ] as [DemandBrushKind, string, string][]
                ).map(([k, lbl, activeCls]) => (
                  <button
                    key={k}
                    onClick={() => setDemandBrushKind(k)}
                    className={`rounded px-2 py-0.5 text-[11px] font-medium ${
                      demandBrushKind === k
                        ? activeCls
                        : "bg-zinc-800 text-zinc-300 hover:bg-zinc-700"
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
                <label className="flex items-center gap-1 text-[10px] font-mono text-zinc-300">
                  R:{demandBrushRadiusM}m
                  <input
                    type="range"
                    min={200}
                    max={1200}
                    step={50}
                    value={demandBrushRadiusM}
                    onChange={(e) => setDemandBrushRadiusM(Number(e.target.value))}
                    className="h-1 w-14 accent-cyan-400"
                  />
                </label>
                <label className="flex items-center gap-1 text-[10px] font-mono text-zinc-300">
                  {demandBrushIntensity.toFixed(1)}x
                  <input
                    type="range"
                    min={1.0}
                    max={5.0}
                    step={0.5}
                    value={demandBrushIntensity}
                    onChange={(e) => setDemandBrushIntensity(Number(e.target.value))}
                    className="h-1 w-14 accent-amber-400"
                  />
                </label>
                {demandBrushes.length > 0 && (
                  <button
                    onClick={() => void clearAllDemandBrushes()}
                    className="rounded bg-rose-950/70 border border-rose-500/40 px-2 py-0.5 text-[10px] text-rose-200 hover:bg-rose-900"
                  >
                    Clear ({demandBrushes.length})
                  </button>
                )}
                <button
                  onClick={() => setEditorTool("inspect")}
                  className="rounded p-1 text-zinc-400 hover:text-white"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </>
            )}

            {editorTool === "isochrone" && (
              <>
                <Compass className="h-3.5 w-3.5 text-emerald-400" />
                <span className="text-zinc-200">
                  Click any location to compute 15/30/45m reachability:
                </span>
                <div className="flex rounded-lg bg-zinc-900 p-0.5 text-[11px]">
                  {(["Transit", "Car"] as const).map((m) => (
                    <button
                      key={m}
                      onClick={() => void setIsochroneMode(m)}
                      className={`rounded px-2 py-0.5 font-medium ${
                        isochroneMode === m
                          ? "bg-emerald-500 text-zinc-950"
                          : "text-zinc-400 hover:text-white"
                      }`}
                    >
                      {m}
                    </button>
                  ))}
                </div>
                <button
                  onClick={() => setEditorTool("inspect")}
                  className="rounded p-1 text-zinc-400 hover:text-white"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </>
            )}
          </div>
        </div>
      )}

      {/* Middle Row */}
      <div className="my-2.5 flex flex-1 items-start justify-between gap-3 overflow-hidden">
        {/* Left Panel: Simulation Runner, Transit Network & Collapsible Ingestion/Catalog */}
        {leftPanelOpen ? (
          <div className="pointer-events-auto flex max-h-full w-80 flex-col gap-2.5 overflow-y-auto rounded-xl border border-zinc-800/90 bg-zinc-950/88 p-3 backdrop-blur-md shadow-xl">
            {/* Simulation Runner Section */}
            {activeCity && (
              <div className="space-y-2 border-b border-zinc-800/80 pb-2.5">
                <div className="flex items-center justify-between">
                  <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-emerald-300">
                    <Activity className="h-3.5 w-3.5" />
                    24h Demand &amp; Traffic Sim
                  </h2>
                  {simStale && (
                    <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[9px] text-amber-300">
                      Outdated
                    </span>
                  )}
                </div>

              <div className="space-y-1.5 text-[11px]">
                <div className="flex items-center justify-between text-zinc-300">
                  <span>Population</span>
                  <div className="flex items-center gap-1.5">
                    {activeCity.stats.estimated_population > 0 &&
                      simPopulation !== activeCity.stats.estimated_population && (
                        <button
                          onClick={() =>
                            setSimPopulation(activeCity.stats.estimated_population)
                          }
                          className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[9px] text-amber-300 hover:bg-zinc-700"
                          title="Reset to OSM building & road density estimate"
                        >
                          Auto ({Math.round(activeCity.stats.estimated_population / 1000)}k)
                        </button>
                      )}
                    <span className="font-mono text-sky-300">
                      {simPopulation.toLocaleString()}
                      {(() => {
                        const rawBrushed = demandBrushes.reduce(
                          (acc, b) => acc + Math.round(Math.max(0, b.brush.added_residents)),
                          0,
                        );
                        const applied = Math.min(650_000, simPopulation + rawBrushed) - simPopulation;
                        if (applied <= 0) return null;
                        const capped = simPopulation + rawBrushed > 650_000;
                        return (
                          <span
                            className="ml-1 text-amber-300"
                            title={
                              capped
                                ? "Additional residents added by demand brushes (clamped at 650k cap)"
                                : "Additional residents added by active demand brushes"
                            }
                          >
                            (+{(applied / 1000).toFixed(1)}k{capped ? " cap" : ""})
                          </span>
                        );
                      })()}
                    </span>
                  </div>
                </div>
                <input
                  type="range"
                  min={5_000}
                  max={600_000}
                  step={5_000}
                  value={simPopulation}
                  onChange={(e) => setSimPopulation(Number(e.target.value))}
                  className="h-1.5 w-full accent-emerald-400"
                />

                <div className="flex justify-between text-zinc-300">
                  <span>Equilibrium Iters (MSA)</span>
                  <span className="font-mono text-sky-300">{simIters}</span>
                </div>
                <input
                  type="range"
                  min={1}
                  max={10}
                  step={1}
                  value={simIters}
                  onChange={(e) => setSimIters(Number(e.target.value))}
                  className="h-1.5 w-full accent-emerald-400"
                />

                <div className="flex justify-between text-zinc-300">
                  <span>Visual Comets (GPU)</span>
                  <span className="font-mono text-sky-300">
                    {(maxVisualTrips / 1000).toFixed(0)}k
                  </span>
                </div>
                <input
                  type="range"
                  min={12_000}
                  max={56_000}
                  step={4_000}
                  value={maxVisualTrips}
                  onChange={(e) => setMaxVisualTrips(Number(e.target.value))}
                  className="h-1.5 w-full accent-sky-400"
                />
              </div>

              <button
                disabled={isSimulating || isIngesting}
                onClick={() => void run24hSimulation()}
                className={`flex w-full items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold text-zinc-950 disabled:opacity-40 transition-colors ${
                  simStale
                    ? "bg-amber-400 hover:bg-amber-300"
                    : "bg-emerald-500 hover:bg-emerald-400"
                }`}
              >
                <Play className="h-3.5 w-3.5" />
                {simStale ? "Re-run 24h Sim (Inputs Updated)" : "Run 24h Equilibrium Simulation"}
              </button>

              {isSimulating && simProgress && (
                <div className="space-y-1 rounded-lg border border-zinc-800 bg-zinc-900/80 p-2">
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="text-emerald-300 font-medium">
                      Iter {simProgress.iteration}/{simProgress.total_iterations}
                    </span>
                    <button
                      onClick={() => void cancelCurrentSimulation()}
                      className="text-rose-400 hover:text-rose-300 text-[10px] uppercase font-semibold"
                    >
                      Cancel
                    </button>
                  </div>
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
                    <div
                      className="h-full bg-emerald-400 transition-all duration-150"
                      style={{ width: `${Math.round(simProgress.fraction * 100)}%` }}
                    />
                  </div>
                  <p className="text-[10px] text-zinc-400 truncate">{simProgress.message}</p>
                </div>
              )}
            </div>
          )}

          {/* Public Transit Network Editor Section */}
          {activeCity && (
            <div className="space-y-2 border-b border-zinc-800/80 pb-2.5">
              <div className="flex items-center justify-between">
                <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-violet-300">
                  <TrainFront className="h-3.5 w-3.5" />
                  Transit Network ({transitSnapshot?.lines.length ?? 0})
                </h2>
                <div className="flex items-center gap-1">
                  <button
                    onClick={() => void importGtfs()}
                    className="rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 text-[10px] font-medium text-zinc-200 hover:bg-zinc-800"
                    title="Import real-world GTFS Static .zip feed"
                  >
                    + GTFS
                  </button>
                  {(transitSnapshot?.lines.length ?? 0) > 0 && (
                    <button
                      onClick={() => void clearTransitNetwork()}
                      className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                      title="Clear all transit lines & depots"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  )}
                </div>
              </div>

              {gtfsStatusMessage && (
                <div className="rounded bg-violet-950/50 border border-violet-500/30 px-2 py-1 text-[10px] text-violet-200">
                  {gtfsStatusMessage}
                </div>
              )}

              {transitSnapshot && transitSnapshot.lines.length > 0 && (
                <>
                  {/* Engineering Validation Status */}
                  <div
                    className={`flex items-center justify-between rounded-lg border px-2 py-1 text-[10px] ${
                      transitSnapshot.validation.error_count > 0
                        ? "border-rose-500/40 bg-rose-950/40 text-rose-200"
                        : transitSnapshot.validation.warning_count > 0
                          ? "border-amber-500/40 bg-amber-950/35 text-amber-200"
                          : "border-emerald-500/40 bg-emerald-950/35 text-emerald-200"
                    }`}
                  >
                    <span className="flex items-center gap-1 font-medium">
                      {transitSnapshot.validation.error_count === 0 ? (
                        <CheckCircle2 className="h-3 w-3" />
                      ) : (
                        <AlertTriangle className="h-3 w-3" />
                      )}
                      {transitSnapshot.validation.error_count === 0
                        ? "Engineering Valid"
                        : `${transitSnapshot.validation.error_count} Errors`}
                    </span>
                    <span className="font-mono">
                      {transitSnapshot.validation.warning_count} warn ·{" "}
                      {transitSnapshot.depots.length} depots
                    </span>
                  </div>

                  {transitSnapshot.validation.issues.length > 0 && (
                    <div className="max-h-20 space-y-0.5 overflow-y-auto pr-0.5 text-[10px]">
                      {transitSnapshot.validation.issues.slice(0, 6).map((iss, idx) => (
                        <div
                          key={idx}
                          className={`truncate rounded px-1.5 py-0.5 ${
                            iss.severity === "Error"
                              ? "bg-rose-950/50 text-rose-300"
                              : "bg-amber-950/40 text-amber-300"
                          }`}
                          title={iss.message}
                        >
                          [{iss.code}] {iss.message}
                        </div>
                      ))}
                    </div>
                  )}

                  {/* Lines List */}
                  <div className="max-h-40 space-y-1 overflow-y-auto pr-0.5">
                    {transitSnapshot.lines.map((line) => {
                      const isSel = selectedLineId === line.id;
                      const hwMin = Math.round(line.peak_headway_s / 60);
                      const nextHw = hwMin <= 3 ? 300 : hwMin <= 5 ? 420 : hwMin <= 7 ? 600 : 180;
                      return (
                        <div
                          key={line.id}
                          className={`rounded-lg border px-2 py-1 text-[11px] transition-colors ${
                            isSel
                              ? "border-violet-500/70 bg-violet-950/40"
                              : "border-zinc-800/80 bg-zinc-900/50 hover:border-zinc-700"
                          }`}
                        >
                          <div className="flex items-center justify-between gap-1">
                            <button
                              onClick={() => void selectLineForProfile(isSel ? null : line.id)}
                              className="flex flex-1 items-center gap-1.5 text-left truncate"
                              title="Click to open longitudinal cross-section profile"
                            >
                              <span
                                className="h-2.5 w-2.5 shrink-0 rounded-full"
                                style={{
                                  backgroundColor: `rgb(${line.color[0]},${line.color[1]},${line.color[2]})`,
                                }}
                              />
                              <span className="font-semibold text-zinc-100 truncate">
                                {line.name}
                              </span>
                              <span className="font-mono text-[9px] text-zinc-400">
                                {line.mode} · {line.length_km.toFixed(1)}km
                              </span>
                            </button>

                            <button
                              onClick={() => void updateLineHeadway(line.id, nextHw)}
                              className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-[9px] text-sky-300 hover:bg-zinc-700"
                              title="Cycle peak headway"
                            >
                              {hwMin}m
                            </button>
                            {line.mode === "Tram" && (
                              <button
                                onClick={() =>
                                  void toggleLineDedicated(line.id, !line.dedicated_lane)
                                }
                                className={`rounded px-1 py-0.5 font-mono text-[9px] ${
                                  line.dedicated_lane
                                    ? "bg-amber-500/20 text-amber-300"
                                    : "bg-zinc-800 text-zinc-500"
                                }`}
                                title="Toggle dedicated lane"
                              >
                                DED
                              </button>
                            )}
                            <button
                              onClick={() => void toggleLineLock(line.id, !line.locked)}
                              className={`rounded p-0.5 ${
                                line.locked
                                  ? "text-amber-300"
                                  : "text-zinc-500 hover:text-zinc-200"
                              }`}
                              title={line.locked ? "Locked (preserved by optimizer)" : "Editable"}
                            >
                              {line.locked ? (
                                <Lock className="h-3 w-3" />
                              ) : (
                                <Unlock className="h-3 w-3" />
                              )}
                            </button>
                            <button
                              onClick={() => void removeTransitLine(line.id)}
                              className="rounded p-0.5 text-zinc-500 hover:text-rose-400"
                              title="Delete line"
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                          <div className="mt-0.5 flex justify-between font-mono text-[9px] text-zinc-500">
                            <span>
                              {line.stop_count} stops · {line.one_way_time_min.toFixed(0)}m run ·{" "}
                              {line.total_fleet} veh
                            </span>
                            <span>
                              {line.mode === "Metro"
                                ? `-${line.max_depth_m.toFixed(0)}m`
                                : `${line.max_grade_pct.toFixed(1)}%`}
                            </span>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}

              {transitSnapshot && transitSnapshot.depots.length > 0 && (
                <div className="space-y-0.5">
                  {transitSnapshot.depots.map((d) => (
                    <div
                      key={d.id}
                      className="flex items-center justify-between rounded bg-zinc-900/60 px-2 py-0.5 font-mono text-[10px] text-zinc-300"
                    >
                      <span className="truncate">
                        {d.name} ({d.capacity_vehicles} veh · {d.land_cost_mult.toFixed(1)}x land)
                      </span>
                      <button
                        onClick={() => void removeDepot(d.id)}
                        className="text-zinc-500 hover:text-rose-400"
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {(!transitSnapshot || transitSnapshot.lines.length === 0) && (
                <p className="text-[10px] text-zinc-500">
                  Pick Metro / Tram / BRT / Bus in the top toolbar to draw lines, or import GTFS.
                </p>
              )}
            </div>
          )}

          {/* City Ingestion & Catalog Section (collapsible when a city is loaded) */}
          <button
            onClick={() => setIngestionExpanded(!showIngestionBody)}
            className="flex w-full items-center justify-between text-left"
          >
            <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-zinc-300">
              {showIngestionBody ? (
                <ChevronDown className="h-3.5 w-3.5 text-zinc-500" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5 text-zinc-500" />
              )}
              <Download className="h-3.5 w-3.5 text-sky-400" />
              City Ingestion &amp; Catalog ({cachedCities.length})
            </h2>
            {activeBoxForArea && (
              <span className="font-mono text-[11px] text-sky-300">
                {selectedAreaKm2.toFixed(1)} km²
              </span>
            )}
          </button>

          {showIngestionBody && (
            <div className="space-y-2">
              {/* Zero-friction 1-click Instant Demo City (works 100% offline!) */}
              <button
                disabled={isIngesting || isSimulating || isBrowserPreview}
                onClick={() => void loadInstantDemoCity()}
                className="flex w-full items-center justify-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-950/50 px-3 py-1.5 text-xs font-semibold text-emerald-200 hover:bg-emerald-900/60 disabled:opacity-40 transition-colors"
                title="Instantly load a 9 km² river & hills demo city with zero network wait"
              >
                <Zap className="h-3.5 w-3.5 text-emerald-400" />
                Load Instant Demo City (Offline)
              </button>

              {/* Quick city camera presets + 1-click 4km² viewport selection */}
              <div className="flex flex-wrap items-center gap-1">
                {QUICK_CITIES.map((c) => (
                  <button
                    key={c.name}
                    onClick={() => {
                      setCityNameInput(c.name);
                      jumpTo(c.lon, c.lat, 13.0);
                    }}
                    className="rounded-md border border-zinc-800 bg-zinc-900/70 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:border-sky-500/50 hover:text-white transition-colors"
                  >
                    {c.name}
                  </button>
                ))}
                <button
                  onClick={() => selectCurrentViewportBox(1.0)}
                  className="ml-auto flex items-center gap-1 rounded-md border border-sky-500/40 bg-sky-950/40 px-1.5 py-0.5 text-[10px] font-medium text-sky-300 hover:bg-sky-900/50"
                  title="Select a 2×2 km (4 km²) zone centered on your current map view"
                >
                  <Crosshair className="h-3 w-3" />
                  Use View (4 km²)
                </button>
              </div>

              <input
                type="text"
                value={cityNameInput}
                onChange={(e) => setCityNameInput(e.target.value)}
                placeholder="Zone name..."
                className="w-full rounded-lg border border-zinc-800 bg-zinc-900/90 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-sky-500 focus:outline-none"
              />

              <div className="flex items-center gap-4 text-[11px] text-zinc-300">
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={fetchDem}
                    onChange={(e) => setFetchDem(e.target.checked)}
                    className="accent-sky-500"
                  />
                  DEM Elevation
                </label>
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={includeBuildings}
                    onChange={(e) => setIncludeBuildings(e.target.checked)}
                    className="accent-sky-500"
                  />
                  Buildings (OSM)
                </label>
              </div>

              {selectedAreaKm2 > 40 && (
                <div className="rounded-lg border border-amber-500/40 bg-amber-950/40 px-2.5 py-1.5 text-[11px] text-amber-200">
                  Zone is {selectedAreaKm2.toFixed(0)} km². Prefer local{" "}
                  <span className="font-mono">.osm.pbf</span> import for zones &gt;40 km².
                </div>
              )}

              <div className="flex gap-2">
                <button
                  disabled={!selectedBbox || isIngesting || isSimulating || isBrowserPreview}
                  onClick={() => void runOverpassIngest()}
                  className="flex flex-1 items-center justify-center gap-1.5 rounded-lg bg-sky-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-40 transition-colors"
                >
                  <Download className="h-3.5 w-3.5" />
                  Fetch Overpass
                </button>
                <button
                  disabled={!selectedBbox || isIngesting || isSimulating || isBrowserPreview}
                  onClick={() => void runPbfIngest()}
                  className="flex items-center justify-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-40 transition-colors"
                >
                  <FileUp className="h-3.5 w-3.5" />
                  .PBF
                </button>
              </div>

              {isIngesting && ingestProgress && (
                <div className="space-y-1.5 rounded-lg border border-zinc-800 bg-zinc-900/80 p-2">
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="text-sky-300 font-medium">{ingestProgress.stage}</span>
                    <button
                      onClick={() => void cancelCurrentIngest()}
                      className="text-rose-400 hover:text-rose-300 text-[10px] uppercase font-semibold"
                    >
                      Cancel
                    </button>
                  </div>
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
                    <div
                      className="h-full bg-sky-400 transition-all duration-200"
                      style={{ width: `${Math.round(ingestProgress.fraction * 100)}%` }}
                    />
                  </div>
                  <p className="text-[10px] text-zinc-400 truncate">{ingestProgress.message}</p>
                </div>
              )}

              {/* Cached Cities Catalog */}
              <div className="mt-1 border-t border-zinc-800/80 pt-2">
                <h3 className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                  <Database className="h-3 w-3" />
                  Cached Cities ({cachedCities.length})
                </h3>
                {cachedCities.length === 0 ? (
                  <p className="text-[11px] text-zinc-500">
                    Click &ldquo;Load Instant Demo City&rdquo; above, or pick a city + &ldquo;Use View&rdquo; to fetch real OSM + DEM.
                  </p>
                ) : (
                  <div className="space-y-1 max-h-40 overflow-y-auto pr-0.5">
                    {cachedCities.map((c) => {
                      const isActive = activeCity?.meta.id === c.id;
                      return (
                        <div
                          key={c.id}
                          className={`group flex items-center justify-between rounded-lg border px-2 py-1.5 text-xs transition-colors ${
                            isActive
                              ? "border-sky-500/60 bg-sky-950/40 text-sky-100"
                              : "border-zinc-800/80 bg-zinc-900/50 text-zinc-300 hover:border-zinc-700"
                          }`}
                        >
                          <button
                            onClick={() => void loadCachedCity(c.id)}
                            className="flex-1 text-left truncate"
                          >
                            <div className="font-medium truncate">{c.name}</div>
                            <div className="font-mono text-[10px] text-zinc-400">
                              {c.area_km2.toFixed(1)} km² · {(c.num_edges / 1000).toFixed(1)}k edges ·{" "}
                              {c.num_buildings >= 1000
                                ? `${(c.num_buildings / 1000).toFixed(1)}k`
                                : c.num_buildings}{" "}
                              bldgs
                            </div>
                          </button>
                          <button
                            onClick={() => void deleteCachedCity(c.id)}
                            className="ml-1 rounded p-1 text-zinc-500 opacity-60 hover:bg-zinc-800 hover:text-rose-400 group-hover:opacity-100"
                            title="Delete cached city"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
        ) : (
          <div />
        )}

        {/* Right Panel: Tabbed Analytics / Optimize Studio (no 3-column pileup!) */}
        {rightPanelOpen ? (
          <div
            className={`pointer-events-auto flex max-h-full flex-col overflow-hidden rounded-xl border bg-zinc-950/88 backdrop-blur-md shadow-xl transition-all ${
              activeCity && optimizerOpen
                ? "w-96 border-violet-500/45"
                : "w-76 border-zinc-800/90"
            }`}
          >
            {activeCity && (
              <div className="shrink-0 grid grid-cols-2 gap-1 border-b border-zinc-800/80 bg-zinc-950/95 p-2 text-[11px]">
                <button
                  onClick={() => setOptimizerOpen(false)}
                  className={`flex items-center justify-center gap-1 rounded-md py-1 font-medium transition-colors ${
                    !optimizerOpen
                      ? "bg-zinc-700 text-white"
                      : "text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  <Layers className="h-3 w-3" />
                  Analytics
                </button>
                <button
                  onClick={() => setOptimizerOpen(true)}
                  className={`flex items-center justify-center gap-1 rounded-md py-1 font-semibold transition-colors ${
                    optimizerOpen
                      ? "bg-violet-600 text-white"
                      : "text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  <Sparkles className="h-3 w-3" />
                  Optimize
                </button>
              </div>
            )}

            <div className="flex flex-1 flex-col gap-2.5 overflow-y-auto p-3">
            {activeCity && optimizerOpen ? (
              <OptimizerDock embedded />
            ) : (
              <>
                <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-zinc-300">
                  <Layers className="h-3.5 w-3.5 text-sky-400" />
                  Layers &amp; Analytics
                </h2>

          <div className="grid grid-cols-4 gap-1 rounded-lg bg-zinc-900 p-1 text-[10px]">
            {(
              [
                ["roadClass", "Roads"],
                ["grade", "Grade %"],
                ["congestion", "Traffic"],
                ["delta", "Δ A/B"],
              ] as const
            ).map(([m, label]) => (
              <button
                key={m}
                disabled={
                  (m === "congestion" && !simResult) ||
                  (m === "delta" && (!simResult || !baselineEdgeLoads))
                }
                onClick={() => setColorMode(m)}
                title={
                  m === "delta" && !baselineEdgeLoads
                    ? "Pin Scenario A first to visualize road congestion delta"
                    : undefined
                }
                className={`rounded-md py-1 font-medium transition-colors disabled:opacity-35 ${
                  colorMode === m
                    ? m === "delta"
                      ? "bg-emerald-600 text-white"
                      : "bg-zinc-700 text-white"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="grid grid-cols-2 gap-1.5 text-[11px] text-zinc-300">
            {(
              [
                ["roads", "Road Graph"],
                ["transit", "Transit Lines"],
                ["buildings3d", "3D Buildings"],
                ["agents", "Live Agents"],
                ["isochrone", "Isochrones"],
                ["desireLines", "Desire Lines"],
                ["h3Hexes", "H3 Demand 3D"],
                ["gateways", "Gateways"],
                ["water", "Water Bodies"],
              ] as const
            ).map(([key, label]) => (
              <label
                key={key}
                className="flex items-center gap-1.5 rounded-lg border border-zinc-800/70 bg-zinc-900/40 px-2 py-1 cursor-pointer hover:border-zinc-700"
              >
                <input
                  type="checkbox"
                  checked={layers[key]}
                  onChange={() => toggleLayer(key)}
                  className="accent-sky-500"
                />
                {label}
              </label>
            ))}
          </div>

          {layers.h3Hexes && simResult && (
            <div className="grid grid-cols-3 gap-1 rounded-lg bg-zinc-900 p-1 text-[10px]">
              <button
                onClick={() => setH3Metric("balance")}
                className={`rounded py-1 font-medium ${
                  h3Metric === "balance" ? "bg-gradient-to-r from-amber-500 to-cyan-500 text-zinc-950 font-semibold" : "text-zinc-400"
                }`}
              >
                H/J Split
              </button>
              <button
                onClick={() => setH3Metric("residents")}
                className={`rounded py-1 font-medium ${
                  h3Metric === "residents" ? "bg-sky-600 text-white" : "text-zinc-400"
                }`}
              >
                Residents
              </button>
              <button
                onClick={() => setH3Metric("jobs")}
                className={`rounded py-1 font-medium ${
                  h3Metric === "jobs" ? "bg-amber-600 text-white" : "text-zinc-400"
                }`}
              >
                Jobs
              </button>
            </div>
          )}

          {/* Isochrone Reachability Summary */}
          {isochroneResult && (
            <div className="space-y-1.5 border-t border-zinc-800/80 pt-2">
              <div className="flex items-center justify-between gap-1">
                <h3 className="flex items-center gap-1 text-[11px] font-semibold uppercase tracking-wider text-emerald-300 truncate">
                  <Compass className="h-3 w-3 shrink-0" />
                  Isochrone ({isochroneResult.mode} ·{" "}
                  {String(Math.floor(isochroneResult.dep_s / 3600) % 24).padStart(2, "0")}:
                  {String(Math.floor((isochroneResult.dep_s % 3600) / 60)).padStart(2, "0")})
                </h3>
                <div className="flex items-center gap-1 shrink-0">
                  {Math.abs(isochroneResult.dep_s - 8 * 3600) > 600 && (
                    <button
                      onClick={() => void setIsochroneDepS(8 * 3600)}
                      className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[9px] text-amber-300 hover:bg-zinc-700"
                      title="Recompute isochrone at 08:00 AM Peak congestion"
                    >
                      08:00
                    </button>
                  )}
                  <button
                    onClick={() =>
                      void setIsochroneMode(isochroneMode === "Transit" ? "Car" : "Transit")
                    }
                    className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-sky-300 hover:bg-zinc-700"
                  >
                    {isochroneMode === "Transit" ? "Car" : "Transit"}
                  </button>
                  <button
                    onClick={clearIsochrone}
                    className="rounded p-0.5 text-zinc-500 hover:text-white"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </div>
              </div>
              <div className="grid grid-cols-3 gap-1 font-mono text-[10px]">
                <div className="rounded bg-emerald-950/50 border border-emerald-500/30 p-1 text-center">
                  <div className="text-[9px] text-emerald-400">≤15m</div>
                  <div className="font-semibold text-emerald-200">
                    {isochroneResult.pct_buildings_15m.toFixed(0)}%
                  </div>
                </div>
                <div className="rounded bg-amber-950/40 border border-amber-500/30 p-1 text-center">
                  <div className="text-[9px] text-amber-400">≤30m</div>
                  <div className="font-semibold text-amber-200">
                    {isochroneResult.pct_buildings_30m.toFixed(0)}%
                  </div>
                </div>
                <div className="rounded bg-rose-950/40 border border-rose-500/30 p-1 text-center">
                  <div className="text-[9px] text-rose-400">≤45m</div>
                  <div className="font-semibold text-rose-200">
                    {isochroneResult.pct_buildings_45m.toFixed(0)}%
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* A/B Scenario Diff Card */}
          {scenarioDiff && (
            <div className="space-y-1.5 border-t border-zinc-800/80 pt-2">
              <div className="flex items-center justify-between">
                <h3 className="flex items-center gap-1 text-[11px] font-semibold uppercase tracking-wider text-sky-300">
                  <GitCompare className="h-3 w-3" />
                  A/B Diff vs {scenarioDiff.baseline_name}
                </h3>
                <div className="flex items-center gap-1">
                  {scenarioDiff.demand_changed && (
                    <span
                      className="rounded bg-amber-500/20 border border-amber-500/40 px-1 py-0.5 font-mono text-[9px] text-amber-300"
                      title={scenarioDiff.candidate_name}
                    >
                      Demand Δ
                    </span>
                  )}
                  <button
                    onClick={() => void clearBaselineA()}
                    className="rounded p-0.5 text-zinc-500 hover:text-white"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </div>
              </div>
              <div className="grid grid-cols-2 gap-1 font-mono text-[10px]">
                <div className="rounded bg-zinc-900/70 p-1">
                  <div className="text-[9px] text-zinc-500">Δ Avg Time</div>
                  <div
                    className={
                      scenarioDiff.delta_avg_travel_time_min <= 0
                        ? "text-emerald-300 font-semibold"
                        : "text-rose-300 font-semibold"
                    }
                  >
                    {scenarioDiff.delta_avg_travel_time_min >= 0 ? "+" : ""}
                    {scenarioDiff.delta_avg_travel_time_min.toFixed(1)} min
                  </div>
                </div>
                <div className="rounded bg-zinc-900/70 p-1">
                  <div className="text-[9px] text-zinc-500">Δ Transit Share</div>
                  <div
                    className={
                      scenarioDiff.delta_transit_share_pct >= 0
                        ? "text-emerald-300 font-semibold"
                        : "text-rose-300 font-semibold"
                    }
                  >
                    {scenarioDiff.delta_transit_share_pct >= 0 ? "+" : ""}
                    {scenarioDiff.delta_transit_share_pct.toFixed(1)}%
                  </div>
                </div>
                <div className="rounded bg-zinc-900/70 p-1">
                  <div className="text-[9px] text-zinc-500">Δ Car VKT</div>
                  <div
                    className={
                      scenarioDiff.delta_car_vkt_km <= 0
                        ? "text-emerald-300"
                        : "text-rose-300"
                    }
                  >
                    {scenarioDiff.delta_car_vkt_km >= 0 ? "+" : ""}
                    {Math.round(scenarioDiff.delta_car_vkt_km).toLocaleString()} km
                  </div>
                </div>
                <div
                  className="rounded bg-zinc-900/70 p-1"
                  title="Net discounted transit cost change vs Scenario A (negative = farebox surplus)"
                >
                  <div className="text-[9px] text-zinc-500">Δ Net Cost (NPV)</div>
                  <div
                    className={
                      scenarioDiff.delta_npv_net_m <= 0
                        ? "text-emerald-300 font-semibold"
                        : "text-amber-300"
                    }
                  >
                    {formatUsdM(scenarioDiff.delta_npv_net_m, 0, true)}
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* Live Financial Economics (CAPEX / OPEX / Farebox / NPV) */}
          {economicsSummary && economicsSummary.lines.length > 0 && (
            <div className="space-y-1.5 border-t border-zinc-800/80 pt-2">
              <div className="flex items-center justify-between">
                <h3 className="flex items-center gap-1 text-[11px] font-semibold uppercase tracking-wider text-amber-300">
                  <Coins className="h-3 w-3" />
                  Economics ({economicsSummary.horizon_years}y NPV)
                </h3>
                {econParams.realistic_budget && (
                  <span
                    className={`rounded px-1.5 py-0.5 font-mono text-[9px] ${
                      economicsSummary.within_budget
                        ? "bg-emerald-500/20 text-emerald-300"
                        : "bg-rose-500/20 text-rose-300"
                    }`}
                  >
                    {economicsSummary.within_budget ? "In Budget" : "Over Cap"}
                  </span>
                )}
              </div>
              <div className="grid grid-cols-2 gap-x-2 gap-y-0.5 font-mono text-[10px]">
                <span className="text-zinc-500">Total CAPEX</span>
                <span className="text-right text-amber-200">
                  ${economicsSummary.capex_total_m.toFixed(1)}M
                </span>
                <span className="text-zinc-500">Annual OPEX</span>
                <span className="text-right text-zinc-200">
                  ${economicsSummary.annual_opex_m.toFixed(1)}M/yr
                </span>
                {economicsSummary.annual_farebox_m > 0 && (
                  <>
                    <span className="text-zinc-500">Farebox Rev.</span>
                    <span className="text-right text-emerald-300">
                      -${economicsSummary.annual_farebox_m.toFixed(1)}M/yr
                    </span>
                  </>
                )}
                <span className="text-zinc-500">Net Subsidy</span>
                <span
                  className={`text-right ${
                    economicsSummary.net_annual_subsidy_m <= 0
                      ? "text-emerald-300"
                      : "text-sky-300"
                  }`}
                  title="OPEX minus farebox revenue (negative = annual operating surplus)"
                >
                  {formatUsdM(economicsSummary.net_annual_subsidy_m, 1)}/yr
                </span>
                <span className="text-zinc-500">Net {economicsSummary.horizon_years}y Cost</span>
                <span
                  className={`text-right font-semibold ${
                    economicsSummary.npv_net_cost_m <= 0
                      ? "text-emerald-300"
                      : "text-zinc-100"
                  }`}
                  title="Discounted CAPEX + net OPEX over horizon (negative = net farebox profit)"
                >
                  {formatUsdM(economicsSummary.npv_net_cost_m, 1)}
                </span>
                <span className="text-zinc-500">Annual CO₂ Δ</span>
                <span
                  className={`text-right ${
                    economicsSummary.annual_co2_saved_tons >= 0
                      ? "text-emerald-300"
                      : "text-rose-300"
                  }`}
                >
                  {economicsSummary.annual_co2_saved_tons >= 0 ? "-" : "+"}
                  {Math.abs(economicsSummary.annual_co2_saved_tons / 1000).toFixed(1)} kt/yr
                </span>
              </div>
            </div>
          )}

          {/* Simulation KPIs */}
          {simResult && (
            <div className="space-y-2 border-t border-zinc-800/80 pt-2">
              <div className="flex items-center justify-between">
                <h3 className="text-[11px] font-semibold uppercase tracking-wider text-emerald-300">
                  24h Equilibrium KPIs
                </h3>
                <span className="font-mono text-[10px] text-zinc-400">
                  1:{simResult.agent_scale}
                </span>
              </div>

              <div className="grid grid-cols-2 gap-1.5">
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-1.5">
                  <div className="text-[9px] uppercase text-zinc-500">Avg / P90 Time</div>
                  <div className="font-mono text-xs font-semibold text-zinc-100">
                    {simResult.metrics.avg_travel_time_min.toFixed(1)} /{" "}
                    {simResult.metrics.p90_travel_time_min.toFixed(1)} min
                  </div>
                </div>
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-1.5">
                  <div className="text-[9px] uppercase text-zinc-500">Car / PT / Walk</div>
                  <div className="font-mono text-xs font-semibold text-sky-300">
                    {simResult.metrics.car_share_pct.toFixed(0)}/
                    <span className="text-violet-300">
                      {simResult.metrics.transit_share_pct.toFixed(0)}
                    </span>
                    /{simResult.metrics.walk_share_pct.toFixed(0)}%
                  </div>
                </div>
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-1.5">
                  <div className="text-[9px] uppercase text-zinc-500">Avg Car Speed</div>
                  <div className="font-mono text-xs font-semibold text-amber-300">
                    {simResult.metrics.avg_car_speed_kmh.toFixed(1)} km/h
                  </div>
                </div>
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-1.5">
                  <div className="text-[9px] uppercase text-zinc-500">Congestion Delay</div>
                  <div className="font-mono text-xs font-semibold text-rose-300">
                    +{(simResult.metrics.congestion_index * 100).toFixed(1)}%
                  </div>
                </div>
              </div>

              <div className="grid grid-cols-2 gap-x-2 gap-y-0.5 font-mono text-[10px]">
                <span className="text-zinc-500">Daily Trips</span>
                <span className="text-right text-zinc-200">
                  {simResult.metrics.total_trips.toLocaleString()}
                </span>
                <span className="text-zinc-500">Total Car VKT</span>
                <span className="text-right text-zinc-200">
                  {Math.round(simResult.metrics.total_vkt_km).toLocaleString()} km
                </span>
                <span className="text-zinc-500">Gridlock Rel.</span>
                <span className="text-right text-zinc-300">
                  {simResult.metrics.gridlock_releases}
                </span>
                <span className="text-zinc-500">Transit Riders</span>
                <span className="text-right text-violet-300">
                  {simResult.metrics.transit_trips.toLocaleString()}
                </span>
                {simResult.metrics.transit_trips > 0 && (
                  <>
                    <span className="text-zinc-500">Avg PT / Xfers</span>
                    <span className="text-right text-violet-200">
                      {simResult.metrics.avg_transit_time_min.toFixed(1)}m ·{" "}
                      {simResult.metrics.avg_transit_transfers.toFixed(2)}
                    </span>
                    <span className="text-zinc-500">Crowding / Denied</span>
                    <span className="text-right text-amber-300">
                      {(simResult.metrics.peak_crowding_ratio * 100).toFixed(0)}% ·{" "}
                      {simResult.metrics.denied_boardings}
                    </span>
                  </>
                )}
                <span className="text-zinc-500">GPU Trips</span>
                <span className="text-right text-zinc-300">
                  {simResult.sampled_visual_trips.toLocaleString()}
                </span>
              </div>

              <HourlyTrafficChart
                departures={simResult.metrics.hourly_departures}
                speeds={simResult.metrics.hourly_avg_speed_kmh}
              />

              {simResult.metrics.line_ridership.length > 0 && (
                <div className="space-y-1 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-1.5">
                  <div className="text-[9px] uppercase text-zinc-400">
                    Line Boardings &amp; Peak Load
                  </div>
                  {simResult.metrics.line_ridership.slice(0, 6).map((lr) => (
                    <div
                      key={lr.line_id}
                      className="flex items-center justify-between font-mono text-[10px]"
                    >
                      <span className="truncate text-zinc-300">{lr.name}</span>
                      <span className="shrink-0 text-violet-300">
                        {lr.daily_boardings.toLocaleString()} ·{" "}
                        <span
                          className={
                            lr.peak_load_factor > 1.0 ? "text-rose-400" : "text-emerald-300"
                          }
                        >
                          {(lr.peak_load_factor * 100).toFixed(0)}%
                        </span>
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {/* Graph & Telemetry */}
          {activeCity && (
            <div className="border-t border-zinc-800/80 pt-2">
              <h3 className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                <Mountain className="h-3 w-3" />
                Graph &amp; Timings
              </h3>
              <div className="grid grid-cols-2 gap-x-2 gap-y-0.5 font-mono text-[10px]">
                <span className="text-zinc-500">Nodes / Edges</span>
                <span className="text-right text-zinc-200">
                  {(activeCity.stats.num_nodes / 1000).toFixed(1)}k /{" "}
                  {(activeCity.stats.num_edges / 1000).toFixed(1)}k
                </span>
                <span className="text-zinc-500">Elevation</span>
                <span className="text-right text-zinc-200">
                  {activeCity.stats.min_elev_m.toFixed(0)}–{activeCity.stats.max_elev_m.toFixed(0)} m
                </span>
                {(simResult ? simResult.timings : activeCity.timings).map((t) => (
                  <div key={t.stage} className="col-span-2 flex justify-between text-zinc-400">
                    <span>{t.stage}</span>
                    <span className="text-emerald-300">{t.duration_ms.toFixed(1)} ms</span>
                  </div>
                ))}
              </div>
            </div>
          )}
              </>
            )}
            </div>
          </div>
        ) : null}
      </div>

      {/* Bottom Row: City X-Ray Cards + Longitudinal Cross-Section + 24h Timeline + Elevation Readout & Dynamic Legend */}
      <div className="flex flex-col gap-2">
        {/* City X-Ray Inspector Cards (Select-Link Bottleneck / Station / Agent Daily Tour) */}
        {(selectLinkResult || inspectedStop || inspectedAgent) && (
          <div className="flex justify-center">
            {selectLinkResult && (
              <div className="pointer-events-auto w-full max-w-lg rounded-xl border border-amber-500/50 bg-zinc-950/94 p-3 text-xs backdrop-blur-md shadow-2xl">
                <div className="flex items-center justify-between border-b border-zinc-800 pb-1.5">
                  <div className="flex items-center gap-2">
                    <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-300">
                      SELECT-LINK X-RAY
                    </span>
                    <span className="font-semibold text-zinc-100">
                      {selectLinkResult.road_class} Link #{selectLinkResult.edge_id}
                    </span>
                    <span className="font-mono text-[10px] text-zinc-500">
                      {selectLinkResult.compute_ms.toFixed(1)} ms
                    </span>
                  </div>
                  <button
                    onClick={clearSelectLink}
                    className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-white"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono text-[11px]">
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">24h Passing Cars</div>
                    <div className="font-semibold text-amber-300">
                      {selectLinkResult.daily_vehicles.toLocaleString()}
                    </div>
                  </div>
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">Peak Delay Ratio</div>
                    <div className="font-semibold text-rose-300">
                      {(selectLinkResult.peak_congestion_ratio * 100).toFixed(0)}%
                    </div>
                  </div>
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">Top OD Flows</div>
                    <div className="font-semibold text-sky-300">
                      {selectLinkResult.top_od_pairs.length} pairs
                    </div>
                  </div>
                </div>
                {selectLinkResult.suggested_corridor_lonlat.length >= 2 && (
                  <div className="mt-2 flex items-center justify-between gap-2 pt-1.5 border-t border-zinc-800/80">
                    <span className="text-[10px] text-zinc-400">
                      Relieve this bottleneck corridor directly:
                    </span>
                    <div className="flex items-center gap-1.5">
                      <button
                        onClick={() => void buildLineFromSelectLink("Tram")}
                        className="rounded-md bg-rose-500/20 border border-rose-500/50 px-2 py-1 text-[10px] font-semibold text-rose-200 hover:bg-rose-500/35"
                      >
                        + Build Tram
                      </button>
                      <button
                        onClick={() => void buildLineFromSelectLink("Metro")}
                        className="rounded-md bg-violet-500/25 border border-violet-500/50 px-2 py-1 text-[10px] font-semibold text-violet-200 hover:bg-violet-500/40"
                      >
                        + Build Metro
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}

            {inspectedStop && activeCity && (
              <div className="pointer-events-auto w-full max-w-md rounded-xl border border-violet-500/50 bg-zinc-950/94 p-3 text-xs backdrop-blur-md shadow-2xl">
                <div className="flex items-center justify-between border-b border-zinc-800 pb-1.5">
                  <div className="flex items-center gap-2">
                    <span className="rounded bg-violet-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-violet-300">
                      STATION
                    </span>
                    <span className="font-semibold text-zinc-100">{inspectedStop.name}</span>
                  </div>
                  <button
                    onClick={() => inspectTransitStop(null)}
                    className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-white"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono text-[11px]">
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">Mode</div>
                    <div className="font-semibold text-violet-300">{inspectedStop.mode}</div>
                  </div>
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">Platform Depth</div>
                    <div className="font-semibold text-sky-300">
                      {inspectedStop.depth_m > 0.5 ? `-${inspectedStop.depth_m.toFixed(0)} m` : "Street"}
                    </div>
                  </div>
                  <div className="rounded-lg bg-zinc-900/80 p-1.5">
                    <div className="text-[9px] text-zinc-500 uppercase">Access Time</div>
                    <div className="font-semibold text-emerald-300">
                      {Math.round(inspectedStop.vertical_access_s)} s
                    </div>
                  </div>
                </div>
                <div className="mt-2 flex items-center justify-between border-t border-zinc-800/80 pt-1.5">
                  <span className="text-[10px] text-zinc-400">
                    Serving{" "}
                    {transitSnapshot?.lines
                      .filter((l) => l.stop_ids.includes(inspectedStop.id))
                      .map((l) => l.name)
                      .join(", ") || "Active Line"}
                  </span>
                  <button
                    onClick={() => {
                      const proj = activeCity.meta.proj;
                      const lon = proj.origin.lon + inspectedStop.x / proj.meters_per_deg_lon;
                      const lat = proj.origin.lat + inspectedStop.y / proj.meters_per_deg_lat;
                      void computeIsochroneAt(lon, lat);
                    }}
                    className="rounded-md bg-emerald-500/20 border border-emerald-500/50 px-2 py-1 text-[10px] font-semibold text-emerald-200 hover:bg-emerald-500/35"
                  >
                    Show 15/30/45m Catchment
                  </button>
                </div>
              </div>
            )}

            {inspectedAgent && (
              <div className="pointer-events-auto w-full max-w-lg rounded-xl border border-sky-500/50 bg-zinc-950/94 p-3 text-xs backdrop-blur-md shadow-2xl">
                <div className="flex items-center justify-between border-b border-zinc-800 pb-1.5">
                  <div className="flex items-center gap-2">
                    <span className="rounded bg-sky-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-sky-300">
                      AGENT #{inspectedAgent.agent_id}
                    </span>
                    <span className="font-mono text-[11px] text-zinc-200">
                      {inspectedAgent.primary_mode} · {inspectedAgent.total_daily_travel_min.toFixed(1)} min/day
                    </span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <button
                      onClick={() => setFollowAgent(!followAgent)}
                      className={`flex items-center gap-1 rounded-md px-2 py-0.5 text-[10px] font-semibold ${
                        followAgent
                          ? "bg-sky-500 text-zinc-950"
                          : "bg-zinc-800 text-sky-300 hover:bg-zinc-700"
                      }`}
                    >
                      <Navigation className="h-3 w-3" />
                      {followAgent ? "Following" : "Follow Camera"}
                    </button>
                    <button
                      onClick={clearInspectedAgent}
                      className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-white"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>
                <div className="mt-2 max-h-28 space-y-1 overflow-y-auto font-mono text-[10px]">
                  {inspectedAgent.legs.map((leg) => {
                    const hh = String(Math.floor(leg.departure_s / 3600) % 24).padStart(2, "0");
                    const mm = String(Math.floor((leg.departure_s % 3600) / 60)).padStart(2, "0");
                    return (
                      <button
                        key={leg.trip_id}
                        type="button"
                        onClick={() => selectAgentLeg(leg.trip_id, leg.departure_s)}
                        title="Click to jump timeline to this trip leg"
                        className={`flex w-full items-center justify-between rounded px-2 py-1 text-left transition-colors ${
                          leg.trip_id === inspectedAgent.selected_trip_id
                            ? "bg-sky-950/60 border border-sky-500/40 text-sky-100"
                            : "bg-zinc-900/70 text-zinc-300 hover:bg-zinc-800/80"
                        }`}
                      >
                        <span>
                          {hh}:{mm} · {leg.purpose}
                        </span>
                        <span>
                          {leg.mode} · {leg.distance_km.toFixed(1)} km ·{" "}
                          <strong className="text-emerald-300">
                            {leg.duration_min.toFixed(1)}m
                          </strong>
                        </span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        )}
        <CrossSectionPanel />
        <TimelineDock />
        <div className="flex items-center justify-between gap-2 pr-10">
          <div className="pointer-events-auto flex items-center gap-3 rounded-lg border border-zinc-800/90 bg-zinc-950/88 px-3 py-1 font-mono text-[11px] text-zinc-400 backdrop-blur-md">
            <MapPin className="h-3.5 w-3.5 text-sky-400" />
            {hoverInfo ? (
              <>
                <span>
                  {hoverInfo.lat.toFixed(5)}, {hoverInfo.lon.toFixed(5)}
                </span>
                <span className="text-zinc-600">|</span>
                <span>
                  ENU ({hoverInfo.local_x.toFixed(0)}m, {hoverInfo.local_y.toFixed(0)}m)
                </span>
                <span className="text-zinc-600">|</span>
                <span className="text-emerald-300">Elev {hoverInfo.elev_m.toFixed(1)} m</span>
                <span className="text-zinc-600">|</span>
                <span className={hoverInfo.slope_pct > 6 ? "text-rose-400" : "text-zinc-200"}>
                  Slope {hoverInfo.slope_pct.toFixed(1)}%
                </span>
              </>
            ) : (
              <span>
                {activeCity
                  ? simResult
                    ? "Click road for Bottleneck X-Ray · Click car/station to inspect · Space play · X X-Ray"
                    : "Run 24h Sim to visualize traffic & demand · Hover map for DEM · X for X-Ray"
                  : "Load Instant Demo City or pick a city zone to start simulating"}
              </span>
            )}
          </div>

          {/* Dynamic Color Legend */}
          {activeCity && (
            <div className="pointer-events-auto hidden md:flex items-center gap-2.5 rounded-lg border border-zinc-800/90 bg-zinc-950/88 px-2.5 py-1 font-mono text-[10px] text-zinc-300 backdrop-blur-md">
              {colorMode === "delta" ? (
                <>
                  <span className="text-zinc-500">Traffic Δ (vs A):</span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-emerald-400" /> Relief
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-slate-500" /> Unchanged
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-rose-500" /> Worse
                  </span>
                </>
              ) : colorMode === "congestion" ? (
                <>
                  <span className="text-zinc-500">Traffic:</span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-emerald-400" /> Free
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-amber-400" /> Slow
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-rose-500" /> Jam
                  </span>
                </>
              ) : colorMode === "grade" ? (
                <>
                  <span className="text-zinc-500">Slope:</span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-emerald-400" /> &lt;3%
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-amber-400" /> 3–7%
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-rose-500" /> &gt;7% (Steep)
                  </span>
                </>
              ) : (
                <>
                  <span className="text-zinc-500">Roads:</span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-pink-400" /> Motorway
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-amber-400" /> Primary
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-sky-400" /> Secondary
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-zinc-500" /> Local
                  </span>
                  {(transitSnapshot?.lines.length ?? 0) > 0 && (
                    <>
                      <span className="text-zinc-700">|</span>
                      <span className="text-zinc-500">PT:</span>
                      <span className="flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-violet-500" /> Metro
                      </span>
                      <span className="flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-rose-500" /> Tram
                      </span>
                      <span className="flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-amber-400" /> BRT
                      </span>
                      <span className="flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-sky-400" /> Bus
                      </span>
                    </>
                  )}
                </>
              )}
              {layers.h3Hexes && simResult && (
                <>
                  <span className="text-zinc-700">|</span>
                  <span className="text-zinc-500">H3:</span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-amber-500" /> Housing
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-cyan-400" /> Jobs
                  </span>
                </>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
