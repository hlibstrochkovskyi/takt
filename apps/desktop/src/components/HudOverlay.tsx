import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  Download,
  Eye,
  EyeOff,
  Lock,
  Navigation,
  PanelLeft,
  PanelRight,
  Pin,
  Play,
  Trash2,
  Undo2,
  Unlock,
  X,
} from "lucide-react";
import { useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import type { DemandBrushKind, EditorTool, TransitMode } from "../ipc/types";
import { useAppStore } from "../store/appStore";
import { CityCatalogContent, CitySwitcher } from "./CitySwitcher";
import { CrossSectionPanel } from "./CrossSectionPanel";
import { OptimizerDock } from "./OptimizerDock";
import { TimelineDock } from "./TimelineDock";
import {
  formatUsdM,
  MODE_DOT_COLORS,
  PrecisionSlider,
  SectionHeader,
  SegmentedControl,
  ToggleSwitch,
} from "./ui";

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
  const w = 240;
  const h = 58;
  const barW = w / 24 - 1.5;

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
    <div className="space-y-1">
      <div className="flex items-center justify-between text-[10px] text-[#7a808d]">
        <span>24h Flow &amp; Speed</span>
        <span className="font-mono text-[#c7cbd4] tabular-nums">
          peak {maxSpd.toFixed(0)} km/h
        </span>
      </div>
      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="h-14 w-full overflow-visible rounded-[5px] border border-white/[0.06] bg-black/25 p-1"
      >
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
              fill="rgba(236, 238, 242, 0.16)"
            />
          );
        })}
        {speedSegments.map((pts, idx) => (
          <polyline
            key={idx}
            fill="none"
            stroke="#eceef2"
            strokeWidth={1.35}
            strokeLinecap="round"
            strokeLinejoin="round"
            points={pts}
          />
        ))}
      </svg>
      <div className="flex justify-between font-mono text-[9px] text-[#5e636e] tabular-nums">
        <span>00h</span>
        <span>06h</span>
        <span>12h</span>
        <span>18h</span>
        <span>23h</span>
      </div>
    </div>
  );
}

const TOOL_ITEMS: Array<{
  tool: EditorTool;
  label: string;
  dotColor?: string;
}> = [
  { tool: "inspect", label: "Select" },
  { tool: "draw_metro", label: "Metro", dotColor: MODE_DOT_COLORS.Metro },
  { tool: "draw_tram", label: "Tram", dotColor: MODE_DOT_COLORS.Tram },
  { tool: "draw_brt", label: "BRT", dotColor: MODE_DOT_COLORS.Brt },
  { tool: "draw_bus", label: "Bus", dotColor: MODE_DOT_COLORS.Bus },
  { tool: "place_depot", label: "Depot" },
  { tool: "brush_demand", label: "Brush" },
  { tool: "isochrone", label: "Reach" },
];

export function HudOverlay() {
  const [cityMenuOpen, setCityMenuOpen] = useState(false);
  const [issuesOpen, setIssuesOpen] = useState(false);
  const [timingsOpen, setTimingsOpen] = useState(false);

  const {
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
    hoveredEntity,
    selectionMode,
    isIngesting,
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
    setIsochroneDepS,
    clearIsochrone,
    setOptimizerOpen,
    pinCurrentAsBaselineA,
    clearBaselineA,
    setSelectionMode,
    setLeftPanelOpen,
    setRightPanelOpen,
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
    computeIsochroneAt,
    exportCaseStudyReport,
    setColorMode,
    toggleLayer,
    clearError,
  } = useAppStore(
    useShallow((s) => ({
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
      hoveredEntity: s.hoveredEntity,
      selectionMode: s.selectionMode,
      isIngesting: s.isIngesting,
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
      setIsochroneDepS: s.setIsochroneDepS,
      clearIsochrone: s.clearIsochrone,
      setOptimizerOpen: s.setOptimizerOpen,
      pinCurrentAsBaselineA: s.pinCurrentAsBaselineA,
      clearBaselineA: s.clearBaselineA,
      setSelectionMode: s.setSelectionMode,
      setLeftPanelOpen: s.setLeftPanelOpen,
      setRightPanelOpen: s.setRightPanelOpen,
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
      computeIsochroneAt: s.computeIsochroneAt,
      exportCaseStudyReport: s.exportCaseStudyReport,
      setColorMode: s.setColorMode,
      toggleLayer: s.toggleLayer,
      clearError: s.clearError,
    })),
  );

  // Close city menu when entering bbox drag mode
  useEffect(() => {
    if (selectionMode) setCityMenuOpen(false);
  }, [selectionMode]);

  const rawBrushedPop = demandBrushes.reduce(
    (acc, b) => acc + Math.round(Math.max(0, b.brush.added_residents)),
    0,
  );
  const appliedBrushedPop = Math.min(650_000, simPopulation + rawBrushedPop) - simPopulation;
  const brushedCapped = simPopulation + rawBrushedPop > 650_000;
  const isDemandViewOn = layers.h3Hexes && layers.desireLines && h3Metric === "balance";

  return (
    <div className="pointer-events-none fixed inset-0 z-10 flex flex-col justify-between p-2.5">
      {/* Floating Map Entity Hover Tooltip */}
      {hoveredEntity && (
        <div
          className="takt-panel pointer-events-none fixed z-40 max-w-[240px] rounded-[6px] px-2.5 py-1.5 text-[11px]"
          style={{
            left: Math.min(hoveredEntity.x + 14, window.innerWidth - 256),
            top: Math.max(52, hoveredEntity.y - 12),
          }}
        >
          <div className="font-medium text-[#eceef2]">{hoveredEntity.title}</div>
          <div className="font-mono text-[10px] text-[#9499a6] tabular-nums">
            {hoveredEntity.subtitle}
          </div>
          {hoveredEntity.detail && (
            <div className="mt-0.5 text-[10px] text-[#6d7380]">{hoveredEntity.detail}</div>
          )}
        </div>
      )}

      {/* Unified Single-Row Top Workbench Bar (40px — never breaks into 2 messy rows) */}
      <header className="takt-panel pointer-events-auto flex h-10 shrink-0 items-center justify-between gap-2 rounded-[8px] px-2">
        {/* Left: Sidebar Toggle + TAKT Wordmark + City Switcher */}
        <div className="flex items-center gap-1.5 min-w-0">
          <button
            type="button"
            onClick={() => setLeftPanelOpen(!leftPanelOpen)}
            className={`takt-btn-ghost flex h-7 w-7 items-center justify-center rounded-[6px] ${
              leftPanelOpen ? "text-[#eceef2]" : "text-[#6d7380]"
            }`}
            title={leftPanelOpen ? "Hide left inspector" : "Show left inspector"}
          >
            <PanelLeft className="h-3.5 w-3.5" strokeWidth={1.5} />
          </button>

          <span className="px-1 text-[11px] font-semibold tracking-[0.16em] text-[#eceef2] uppercase select-none">
            Takt
          </span>

          <span className="h-3.5 w-[1px] bg-white/[0.08]" />

          <CitySwitcher open={cityMenuOpen} setOpen={setCityMenuOpen} />
        </div>

        {/* Center: Compact Segmented Tool Rail */}
        {activeCity && (
          <div className="flex items-center gap-0.5 rounded-[6px] border border-white/[0.06] bg-black/35 p-0.5 overflow-x-auto">
            {TOOL_ITEMS.map(({ tool, label, dotColor }) => {
              const active = editorTool === tool;
              return (
                <button
                  key={tool}
                  type="button"
                  onClick={() => setEditorTool(tool)}
                  className={`flex h-6 items-center gap-1.5 rounded-[5px] px-2 text-[11px] font-medium whitespace-nowrap transition-all duration-100 ${
                    active
                      ? "bg-[#252830] text-[#eceef2] shadow-[inset_0_1px_0_rgba(255,255,255,0.08)]"
                      : "text-[#7a808d] hover:text-[#c7cbd4]"
                  }`}
                >
                  {dotColor && (
                    <span
                      className="h-1.5 w-1.5 rounded-full shrink-0"
                      style={{ backgroundColor: dotColor, opacity: active ? 1 : 0.6 }}
                    />
                  )}
                  {label}
                </button>
              );
            })}
          </div>
        )}

        {/* Right: Quiet Monochrome View Actions */}
        <div className="flex items-center gap-1 shrink-0">
          {selectionMode && (
            <button
              type="button"
              onClick={() => setSelectionMode(false)}
              className="takt-btn-primary flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium"
              title="Cancel box selection (Esc)"
            >
              Drag BBox…
              <X className="h-3 w-3" strokeWidth={1.8} />
            </button>
          )}

          {activeCity && (
            <>
              <button
                type="button"
                onClick={() => toggleLayer("xray")}
                className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors ${
                  layers.xray
                    ? "bg-[#eceef2] text-[#0b0c0e]"
                    : "takt-btn-ghost text-[#9499a6]"
                }`}
                title="Toggle subterranean X-Ray view (X)"
              >
                <Eye className="h-3.5 w-3.5" strokeWidth={1.5} />
                <span className="hidden lg:inline">X-Ray</span>
              </button>

              <button
                type="button"
                disabled={!simResult}
                onClick={toggleDemandView}
                className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors disabled:opacity-30 ${
                  isDemandViewOn
                    ? "bg-[#eceef2] text-[#0b0c0e]"
                    : "takt-btn-ghost text-[#9499a6]"
                }`}
                title="Toggle 3D H3 Housing/Jobs towers + desire arcs"
              >
                Demand
              </button>

              {pinnedBaselineName ? (
                <div className="flex h-7 items-center rounded-[6px] border border-white/[0.14] bg-white/[0.06] text-[#eceef2]">
                  <button
                    type="button"
                    onClick={() => {
                      setRightPanelOpen(true);
                      setOptimizerOpen(false);
                      if (baselineEdgeLoads && simResult) {
                        setColorMode(colorMode === "delta" ? "congestion" : "delta");
                      }
                    }}
                    className="flex h-full items-center gap-1.5 px-2 text-[11px] font-medium hover:text-white"
                    title={`Pinned "${pinnedBaselineName}" · Click to toggle Δ A/B road view`}
                  >
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />
                    A/B
                  </button>
                  <button
                    type="button"
                    onClick={() => void clearBaselineA()}
                    className="flex h-full items-center border-l border-white/[0.08] px-1.5 text-[#7a808d] hover:text-white"
                    title={`Unpin ${pinnedBaselineName}`}
                  >
                    <X className="h-3 w-3" strokeWidth={1.5} />
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  disabled={!simResult}
                  onClick={() => void pinCurrentAsBaselineA()}
                  className="takt-btn-ghost flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium disabled:opacity-30"
                  title="Pin current 24h simulation as Baseline A"
                >
                  <Pin className="h-3 w-3" strokeWidth={1.5} />
                  Pin A
                </button>
              )}

              <button
                type="button"
                disabled={!simResult}
                onClick={() => void exportCaseStudyReport()}
                className="takt-btn-ghost flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium disabled:opacity-30"
                title="Export HTML Case Study Report"
              >
                <Download className="h-3.5 w-3.5" strokeWidth={1.5} />
                <span className="hidden xl:inline">Export</span>
              </button>
            </>
          )}

          <span className="h-3.5 w-[1px] bg-white/[0.08]" />

          <button
            type="button"
            onClick={() => setRightPanelOpen(!rightPanelOpen)}
            className={`takt-btn-ghost flex h-7 w-7 items-center justify-center rounded-[6px] ${
              rightPanelOpen ? "text-[#eceef2]" : "text-[#6d7380]"
            }`}
            title={rightPanelOpen ? "Hide right inspector" : "Show right inspector"}
          >
            <PanelRight className="h-3.5 w-3.5" strokeWidth={1.5} />
          </button>
        </div>
      </header>

      {/* Global Error / Preview Toast */}
      {(error || isBrowserPreview) && (
        <div className="mt-2 flex flex-col items-center gap-1.5">
          {isBrowserPreview && (
            <div className="takt-panel pointer-events-auto flex items-center gap-2 rounded-[6px] px-3 py-1.5 text-[11px] text-[#c7cbd4]">
              <span>
                Browser preview mode — run{" "}
                <code className="rounded bg-white/[0.07] px-1 py-0.5 font-mono text-[10px] text-[#eceef2]">
                  npm run tauri dev
                </code>{" "}
                for the native Rust engine.
              </span>
            </div>
          )}
          {error && (
            <div className="takt-panel pointer-events-auto flex max-w-lg items-start gap-2 rounded-[6px] border-rose-500/35 bg-[#1b1113]/95 px-3 py-2 text-[11px] text-rose-200">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" strokeWidth={1.5} />
              <span className="break-words">{error}</span>
              <button
                type="button"
                onClick={clearError}
                className="ml-2 rounded p-0.5 text-rose-300/70 hover:text-white shrink-0"
              >
                <X className="h-3.5 w-3.5" strokeWidth={1.5} />
              </button>
            </div>
          )}
        </div>
      )}

      {/* Active Tool Contextual Strip (only when drafting / depot / brush / reach) */}
      {activeCity && editorTool !== "inspect" && (
        <div className="mt-2 flex justify-center">
          <div className="takt-panel pointer-events-auto flex h-9 items-center gap-2.5 rounded-[7px] px-3 text-[11px]">
            {editorTool.startsWith("draw_") && (
              <>
                <span className="text-[#c7cbd4] font-medium tabular-nums">
                  Place stops · {draftWaypoints.length} pts
                </span>
                {(editorTool === "draw_tram" || editorTool === "draw_brt") && (
                  <>
                    <span className="h-3.5 w-[1px] bg-white/[0.08]" />
                    <ToggleSwitch
                      checked={editorTool === "draw_brt" || draftDedicatedLane}
                      disabled={editorTool === "draw_brt"}
                      onChange={setDraftDedicatedLane}
                      label="Dedicated"
                    />
                    <ToggleSwitch
                      checked={draftTspEnabled}
                      onChange={setDraftTspEnabled}
                      label="TSP"
                    />
                  </>
                )}
                <span className="h-3.5 w-[1px] bg-white/[0.08]" />
                <ToggleSwitch
                  checked={draftLocked}
                  onChange={setDraftLocked}
                  label="Lock"
                />
                <button
                  type="button"
                  disabled={draftWaypoints.length === 0}
                  onClick={undoDraftWaypoint}
                  className="takt-btn-secondary flex h-6 w-6 items-center justify-center rounded-[5px] disabled:opacity-30"
                  title="Undo waypoint (Backspace)"
                >
                  <Undo2 className="h-3 w-3" strokeWidth={1.5} />
                </button>
                <button
                  type="button"
                  disabled={draftWaypoints.length < 2}
                  onClick={() => void commitDraftLine()}
                  className="takt-btn-primary h-6 rounded-[5px] px-2.5 text-[11px] font-medium disabled:opacity-30"
                >
                  Build
                </button>
                <button
                  type="button"
                  onClick={() => {
                    clearDraftWaypoints();
                    setEditorTool("inspect");
                  }}
                  className="takt-btn-ghost rounded p-1"
                  title="Cancel (Esc)"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                </button>
              </>
            )}

            {editorTool === "place_depot" && (
              <>
                <span className="text-[#9499a6]">Place depot:</span>
                <div className="w-52">
                  <SegmentedControl
                    size="xs"
                    value={depotMode}
                    onChange={(m) => setDepotMode(m as TransitMode)}
                    options={[
                      { value: "Metro", label: "Metro", dotColor: MODE_DOT_COLORS.Metro },
                      { value: "Tram", label: "Tram", dotColor: MODE_DOT_COLORS.Tram },
                      { value: "Brt", label: "BRT", dotColor: MODE_DOT_COLORS.Brt },
                      { value: "Bus", label: "Bus", dotColor: MODE_DOT_COLORS.Bus },
                    ]}
                  />
                </div>
                <button
                  type="button"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                </button>
              </>
            )}

            {editorTool === "brush_demand" && (
              <>
                <div className="w-44">
                  <SegmentedControl
                    size="xs"
                    value={demandBrushKind}
                    onChange={(k) => setDemandBrushKind(k as DemandBrushKind)}
                    options={[
                      { value: "residents", label: "+Housing", dotColor: "#f59e0b" },
                      { value: "jobs", label: "+Jobs", dotColor: "#22d3ee" },
                      { value: "mixed", label: "+Mixed", dotColor: "#a78bfa" },
                    ]}
                  />
                </div>
                <div className="flex items-center gap-1.5 font-mono text-[10px] text-[#9499a6] tabular-nums">
                  <span>{demandBrushRadiusM}m</span>
                  <input
                    type="range"
                    min={200}
                    max={1200}
                    step={50}
                    value={demandBrushRadiusM}
                    onChange={(e) => setDemandBrushRadiusM(Number(e.target.value))}
                    className="takt-range w-14"
                  />
                </div>
                <div className="flex items-center gap-1.5 font-mono text-[10px] text-[#9499a6] tabular-nums">
                  <span>{demandBrushIntensity.toFixed(1)}×</span>
                  <input
                    type="range"
                    min={1.0}
                    max={5.0}
                    step={0.5}
                    value={demandBrushIntensity}
                    onChange={(e) => setDemandBrushIntensity(Number(e.target.value))}
                    className="takt-range w-12"
                  />
                </div>
                {demandBrushes.length > 0 && (
                  <button
                    type="button"
                    onClick={() => void clearAllDemandBrushes()}
                    className="takt-btn-secondary h-6 rounded-[5px] px-2 text-[10px] text-rose-300"
                  >
                    Clear ({demandBrushes.length})
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                </button>
              </>
            )}

            {editorTool === "isochrone" && (
              <>
                <span className="text-[#9499a6]">Click map for 15/30/45m reachability:</span>
                <div className="w-28">
                  <SegmentedControl
                    size="xs"
                    value={isochroneMode}
                    onChange={(m) => void setIsochroneMode(m)}
                    options={[
                      { value: "Transit", label: "Transit" },
                      { value: "Car", label: "Car" },
                    ]}
                  />
                </div>
                <button
                  type="button"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                </button>
              </>
            )}
          </div>
        </div>
      )}

      {/* Middle Row: Left & Right Inspectors */}
      <div className="my-2 flex flex-1 items-start justify-between gap-2.5 overflow-hidden">
        {/* Left Panel: Clean Startup Launcher (no city) OR Simulation + Network Inspector */}
        {leftPanelOpen ? (
          !activeCity ? (
            <div className="takt-panel pointer-events-auto flex max-h-full w-[304px] flex-col overflow-y-auto rounded-[8px] p-3">
              <div className="mb-2.5 border-b border-white/[0.06] pb-2">
                <div className="text-[12px] font-medium text-[#eceef2]">Open City</div>
              </div>
              <CityCatalogContent />
            </div>
          ) : (
            <aside className="takt-panel pointer-events-auto flex max-h-full w-[264px] flex-col gap-3 overflow-y-auto rounded-[8px] p-3">
              {/* Simulation Section */}
              <div className="space-y-2.5">
                <SectionHeader
                  title="Simulation"
                  right={
                    simStale ? (
                      <span className="flex items-center gap-1 font-mono text-[10px] text-amber-300/90">
                        <span className="h-1.5 w-1.5 rounded-full bg-amber-400" />
                        Stale
                      </span>
                    ) : null
                  }
                />

                <div className="space-y-2">
                  <PrecisionSlider
                    label="Population"
                    value={simPopulation}
                    min={5_000}
                    max={600_000}
                    step={5_000}
                    onChange={setSimPopulation}
                    rightExtra={
                      activeCity.stats.estimated_population > 0 &&
                      simPopulation !== activeCity.stats.estimated_population ? (
                        <button
                          type="button"
                          onClick={() =>
                            setSimPopulation(activeCity.stats.estimated_population)
                          }
                          className="rounded-[4px] bg-white/[0.06] px-1 py-0.5 font-mono text-[9px] text-[#9499a6] hover:text-[#eceef2]"
                          title="Reset to estimated urban population"
                        >
                          Auto
                        </button>
                      ) : null
                    }
                    valueDisplay={
                      <>
                        {simPopulation.toLocaleString()}
                        {appliedBrushedPop > 0 && (
                          <span
                            className="ml-1 text-amber-300/90"
                            title={
                              brushedCapped
                                ? "Added by brushes (capped at 650k)"
                                : "Added by demand brushes"
                            }
                          >
                            +{(appliedBrushedPop / 1000).toFixed(1)}k
                          </span>
                        )}
                      </>
                    }
                  />

                  <PrecisionSlider
                    label="Equilibrium Iters"
                    valueDisplay={simIters}
                    value={simIters}
                    min={1}
                    max={10}
                    step={1}
                    onChange={setSimIters}
                  />

                  <PrecisionSlider
                    label="GPU Comets"
                    valueDisplay={`${(maxVisualTrips / 1000).toFixed(0)}k`}
                    value={maxVisualTrips}
                    min={12_000}
                    max={56_000}
                    step={4_000}
                    onChange={setMaxVisualTrips}
                  />
                </div>

                <button
                  type="button"
                  disabled={isSimulating || isIngesting}
                  onClick={() => void run24hSimulation()}
                  className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-medium disabled:opacity-35"
                >
                  {simStale && <span className="h-1.5 w-1.5 rounded-full bg-amber-600" />}
                  <Play className="h-3 w-3" strokeWidth={2} />
                  {simStale ? "Update 24h" : "Run 24h"}
                </button>

                {isSimulating && simProgress && (
                  <div className="space-y-1.5 rounded-[6px] border border-white/[0.07] bg-black/35 p-2">
                    <div className="flex items-center justify-between text-[10px] tabular-nums">
                      <span className="font-medium text-[#eceef2]">
                        Iter {simProgress.iteration}/{simProgress.total_iterations}
                      </span>
                      <button
                        type="button"
                        onClick={() => void cancelCurrentSimulation()}
                        className="text-rose-400 hover:text-rose-300 font-medium"
                      >
                        Cancel
                      </button>
                    </div>
                    <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.08]">
                      <div
                        className="h-full bg-[#eceef2] transition-all duration-150"
                        style={{ width: `${Math.round(simProgress.fraction * 100)}%` }}
                      />
                    </div>
                    <p className="truncate text-[10px] text-[#7a808d]">{simProgress.message}</p>
                  </div>
                )}
              </div>

              {/* Network Section */}
              <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
                <SectionHeader
                  title={`Network (${transitSnapshot?.lines.length ?? 0})`}
                  right={
                    <div className="flex items-center gap-1">
                      <button
                        type="button"
                        onClick={() => void importGtfs()}
                        className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10px] font-medium"
                        title="Import GTFS Static .zip feed"
                      >
                        + GTFS
                      </button>
                      {(transitSnapshot?.lines.length ?? 0) > 0 && (
                        <button
                          type="button"
                          onClick={() => void clearTransitNetwork()}
                          className="takt-btn-ghost rounded p-1 hover:text-rose-400"
                          title="Clear transit network"
                        >
                          <Trash2 className="h-3 w-3" strokeWidth={1.5} />
                        </button>
                      )}
                    </div>
                  }
                />

                {gtfsStatusMessage && (
                  <div className="rounded-[5px] border border-white/[0.08] bg-white/[0.04] px-2 py-1 text-[10px] text-[#c7cbd4]">
                    {gtfsStatusMessage}
                  </div>
                )}

                {transitSnapshot && transitSnapshot.lines.length > 0 ? (
                  <>
                    {/* Compact collapsible engineering validation status (1 line by default) */}
                    <button
                      type="button"
                      onClick={() => setIssuesOpen(!issuesOpen)}
                      className="flex w-full items-center justify-between rounded-[5px] border border-white/[0.06] bg-black/25 px-2 py-1 text-[10px] transition-colors hover:border-white/[0.12]"
                    >
                      <span className="flex items-center gap-1.5 font-medium">
                        <span
                          className={`h-1.5 w-1.5 rounded-full ${
                            transitSnapshot.validation.error_count > 0
                              ? "bg-rose-400"
                              : transitSnapshot.validation.warning_count > 0
                                ? "bg-amber-400"
                                : "bg-emerald-400"
                          }`}
                        />
                        <span className="text-[#c7cbd4]">
                          {transitSnapshot.validation.error_count === 0
                            ? "Valid"
                            : `${transitSnapshot.validation.error_count} Errors`}
                        </span>
                      </span>
                      <span className="flex items-center gap-1 font-mono text-[#6d7380] tabular-nums">
                        {transitSnapshot.validation.warning_count}w ·{" "}
                        {transitSnapshot.depots.length}d
                        {transitSnapshot.validation.issues.length > 0 &&
                          (issuesOpen ? (
                            <ChevronDown className="h-3 w-3" strokeWidth={1.5} />
                          ) : (
                            <ChevronRight className="h-3 w-3" strokeWidth={1.5} />
                          ))}
                      </span>
                    </button>

                    {issuesOpen && transitSnapshot.validation.issues.length > 0 && (
                      <div className="max-h-24 space-y-0.5 overflow-y-auto text-[10px]">
                        {transitSnapshot.validation.issues.slice(0, 8).map((iss, idx) => (
                          <div
                            key={idx}
                            className={`truncate rounded-[4px] px-1.5 py-0.5 ${
                              iss.severity === "Error"
                                ? "bg-rose-500/10 text-rose-300"
                                : "bg-amber-500/10 text-amber-200/85"
                            }`}
                            title={iss.message}
                          >
                            {iss.message}
                          </div>
                        ))}
                      </div>
                    )}

                    {/* Clean Hairline Line List */}
                    <div className="max-h-52 divide-y divide-white/[0.05] overflow-y-auto rounded-[6px] border border-white/[0.06] bg-black/20">
                      {transitSnapshot.lines.map((line) => {
                        const isSel = selectedLineId === line.id;
                        const hwMin = Math.round(line.peak_headway_s / 60);
                        const nextHw =
                          hwMin <= 3 ? 300 : hwMin <= 5 ? 420 : hwMin <= 7 ? 600 : 180;
                        return (
                          <div
                            key={line.id}
                            className={`group px-2 py-1.5 transition-colors ${
                              isSel ? "bg-white/[0.075]" : "hover:bg-white/[0.035]"
                            }`}
                          >
                            <div className="flex items-center justify-between gap-1">
                              <button
                                type="button"
                                onClick={() => void selectLineForProfile(isSel ? null : line.id)}
                                className="flex flex-1 items-center gap-1.5 text-left min-w-0"
                                title="Open longitudinal elevation profile"
                              >
                                <span
                                  className="h-2 w-2 shrink-0 rounded-full"
                                  style={{
                                    backgroundColor: `rgb(${line.color[0]},${line.color[1]},${line.color[2]})`,
                                  }}
                                />
                                <span className="truncate text-[11px] font-medium text-[#eceef2]">
                                  {line.name}
                                </span>
                                <span className="font-mono text-[9px] text-[#6d7380] tabular-nums">
                                  {line.length_km.toFixed(1)}km
                                </span>
                              </button>

                              <button
                                type="button"
                                onClick={() => void updateLineHeadway(line.id, nextHw)}
                                className="rounded-[4px] bg-white/[0.05] px-1 py-0.5 font-mono text-[9px] text-[#c7cbd4] tabular-nums hover:bg-white/[0.1]"
                                title="Cycle peak headway"
                              >
                                {hwMin}m
                              </button>
                              {line.mode === "Tram" && (
                                <button
                                  type="button"
                                  onClick={() =>
                                    void toggleLineDedicated(line.id, !line.dedicated_lane)
                                  }
                                  className={`rounded-[4px] px-1 py-0.5 font-mono text-[9px] ${
                                    line.dedicated_lane
                                      ? "bg-white/[0.12] text-[#eceef2]"
                                      : "text-[#5e636e] hover:text-[#9499a6]"
                                  }`}
                                  title="Toggle dedicated lane"
                                >
                                  DED
                                </button>
                              )}
                              <button
                                type="button"
                                onClick={() => void toggleLineLock(line.id, !line.locked)}
                                className={`rounded p-0.5 transition-colors ${
                                  line.locked
                                    ? "text-amber-300"
                                    : "text-[#5e636e] opacity-40 group-hover:opacity-100 hover:text-[#eceef2]"
                                }`}
                                title={line.locked ? "Locked" : "Lock line for optimizer"}
                              >
                                {line.locked ? (
                                  <Lock className="h-3 w-3" strokeWidth={1.6} />
                                ) : (
                                  <Unlock className="h-3 w-3" strokeWidth={1.5} />
                                )}
                              </button>
                              <button
                                type="button"
                                onClick={() => void removeTransitLine(line.id)}
                                className="rounded p-0.5 text-[#5e636e] opacity-0 transition-opacity group-hover:opacity-100 hover:text-rose-400"
                                title="Delete line"
                              >
                                <Trash2 className="h-3 w-3" strokeWidth={1.5} />
                              </button>
                            </div>

                            <div className="mt-0.5 flex justify-between pl-3.5 font-mono text-[9px] text-[#6d7380] tabular-nums">
                              <span>
                                {line.stop_count} stops · {line.one_way_time_min.toFixed(0)}m ·{" "}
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
                ) : (
                  <div className="rounded-[5px] border border-dashed border-white/[0.07] py-3 text-center text-[11px] text-[#5e636e]">
                    No transit lines
                  </div>
                )}

                {transitSnapshot && transitSnapshot.depots.length > 0 && (
                  <div className="space-y-0.5 pt-0.5">
                    {transitSnapshot.depots.map((d) => (
                      <div
                        key={d.id}
                        className="group flex items-center justify-between rounded-[4px] px-1.5 py-0.5 font-mono text-[10px] text-[#7a808d] hover:bg-white/[0.035] tabular-nums"
                      >
                        <span className="truncate">
                          {d.name} · {d.capacity_vehicles} veh
                        </span>
                        <button
                          type="button"
                          onClick={() => void removeDepot(d.id)}
                          className="text-[#5e636e] opacity-0 group-hover:opacity-100 hover:text-rose-400"
                        >
                          <X className="h-3 w-3" strokeWidth={1.5} />
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </aside>
          )
        ) : (
          <div />
        )}

        {/* Right Panel: Tabbed Analytics / Optimize Inspector */}
        {rightPanelOpen ? (
          <aside
            className={`takt-panel pointer-events-auto flex max-h-full flex-col overflow-hidden rounded-[8px] transition-[width] duration-150 ${
              activeCity && optimizerOpen ? "w-[312px]" : "w-[276px]"
            }`}
          >
            {activeCity && (
              <div className="shrink-0 border-b border-white/[0.06] p-2">
                <SegmentedControl
                  value={optimizerOpen ? "optimize" : "analytics"}
                  onChange={(v) => setOptimizerOpen(v === "optimize")}
                  options={[
                    { value: "analytics", label: "Analytics" },
                    { value: "optimize", label: "Optimize" },
                  ]}
                />
              </div>
            )}

            <div className="flex flex-1 flex-col gap-3 overflow-y-auto p-3">
              {activeCity && optimizerOpen ? (
                <OptimizerDock embedded />
              ) : (
                <>
                  {/* Map Display & Flat Layer List */}
                  <div className="space-y-2">
                    <SectionHeader title="Display" />

                    <SegmentedControl
                      size="xs"
                      value={colorMode}
                      onChange={setColorMode}
                      options={[
                        { value: "roadClass", label: "Roads" },
                        { value: "grade", label: "Grade" },
                        { value: "congestion", label: "Traffic", disabled: !simResult },
                        {
                          value: "delta",
                          label: "Δ A/B",
                          disabled: !simResult || !baselineEdgeLoads,
                          title: !baselineEdgeLoads
                            ? "Pin Baseline A first to inspect Δ A/B"
                            : undefined,
                        },
                      ]}
                    />

                    {/* Figma/QGIS-style flat visibility toggles — zero boxed checkboxes */}
                    <div className="grid grid-cols-2 gap-x-2 gap-y-0.5 pt-0.5">
                      {(
                        [
                          ["roads", "Roads"],
                          ["transit", "Transit"],
                          ["buildings3d", "Buildings 3D"],
                          ["agents", "Vehicles"],
                          ["isochrone", "Isochrone"],
                          ["desireLines", "Desire Arcs"],
                          ["h3Hexes", "H3 Demand"],
                          ["gateways", "Gateways"],
                          ["water", "Water"],
                        ] as const
                      ).map(([key, label]) => {
                        const on = layers[key];
                        return (
                          <button
                            key={key}
                            type="button"
                            onClick={() => toggleLayer(key)}
                            className={`flex items-center justify-between rounded-[4px] px-1.5 py-1 text-[11px] transition-colors hover:bg-white/[0.05] ${
                              on ? "text-[#eceef2]" : "text-[#5e636e]"
                            }`}
                          >
                            <span className="truncate">{label}</span>
                            {on ? (
                              <Eye className="h-3 w-3 shrink-0 text-[#9499a6]" strokeWidth={1.5} />
                            ) : (
                              <EyeOff className="h-3 w-3 shrink-0 text-[#454a54]" strokeWidth={1.5} />
                            )}
                          </button>
                        );
                      })}
                    </div>

                    {layers.h3Hexes && simResult && (
                      <SegmentedControl
                        size="xs"
                        value={h3Metric}
                        onChange={setH3Metric}
                        options={[
                          { value: "balance", label: "H/J Split" },
                          { value: "residents", label: "Housing" },
                          { value: "jobs", label: "Jobs" },
                        ]}
                      />
                    )}
                  </div>

                  {/* Isochrone Reachability */}
                  {isochroneResult && (
                    <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
                      <SectionHeader
                        title={`Reach · ${isochroneResult.mode} ${String(
                          Math.floor(isochroneResult.dep_s / 3600) % 24,
                        ).padStart(2, "0")}:${String(
                          Math.floor((isochroneResult.dep_s % 3600) / 60),
                        ).padStart(2, "0")}`}
                        right={
                          <div className="flex items-center gap-1">
                            {Math.abs(isochroneResult.dep_s - 8 * 3600) > 600 && (
                              <button
                                type="button"
                                onClick={() => void setIsochroneDepS(8 * 3600)}
                                className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 font-mono text-[9px]"
                                title="Recompute at 08:00 AM Peak"
                              >
                                08:00
                              </button>
                            )}
                            <button
                              type="button"
                              onClick={() =>
                                void setIsochroneMode(
                                  isochroneMode === "Transit" ? "Car" : "Transit",
                                )
                              }
                              className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10px]"
                            >
                              {isochroneMode === "Transit" ? "Car" : "Transit"}
                            </button>
                            <button
                              type="button"
                              onClick={clearIsochrone}
                              className="takt-btn-ghost rounded p-0.5"
                            >
                              <X className="h-3 w-3" strokeWidth={1.5} />
                            </button>
                          </div>
                        }
                      />
                      <div className="grid grid-cols-3 divide-x divide-white/[0.06] rounded-[6px] border border-white/[0.07] bg-black/25 py-1.5 font-mono tabular-nums">
                        <div className="text-center">
                          <div className="text-[9px] text-[#6d7380]">≤15m</div>
                          <div className="text-[12px] font-medium text-emerald-400/90">
                            {isochroneResult.pct_buildings_15m.toFixed(0)}%
                          </div>
                        </div>
                        <div className="text-center">
                          <div className="text-[9px] text-[#6d7380]">≤30m</div>
                          <div className="text-[12px] font-medium text-amber-300/90">
                            {isochroneResult.pct_buildings_30m.toFixed(0)}%
                          </div>
                        </div>
                        <div className="text-center">
                          <div className="text-[9px] text-[#6d7380]">≤45m</div>
                          <div className="text-[12px] font-medium text-[#c7cbd4]">
                            {isochroneResult.pct_buildings_45m.toFixed(0)}%
                          </div>
                        </div>
                      </div>
                    </div>
                  )}

                  {/* A/B Diff vs Baseline A */}
                  {scenarioDiff && (
                    <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
                      <SectionHeader
                        title={`Diff vs ${scenarioDiff.baseline_name}`}
                        right={
                          <div className="flex items-center gap-1">
                            {scenarioDiff.demand_changed && (
                              <span
                                className="rounded-[4px] bg-amber-500/15 px-1.5 py-0.5 font-mono text-[9px] text-amber-300"
                                title={scenarioDiff.candidate_name}
                              >
                                Demand Δ
                              </span>
                            )}
                            <button
                              type="button"
                              onClick={() => void clearBaselineA()}
                              className="takt-btn-ghost rounded p-0.5"
                              title="Unpin Baseline A"
                            >
                              <X className="h-3 w-3" strokeWidth={1.5} />
                            </button>
                          </div>
                        }
                      />
                      <div className="grid grid-cols-2 gap-x-3 gap-y-1.5 font-mono text-[11px] tabular-nums">
                        <div>
                          <div className="text-[9px] font-sans text-[#6d7380]">Avg Time</div>
                          <div
                            className={
                              scenarioDiff.delta_avg_travel_time_min <= 0
                                ? "text-emerald-400/90"
                                : "text-rose-400/90"
                            }
                          >
                            {scenarioDiff.delta_avg_travel_time_min >= 0 ? "+" : ""}
                            {scenarioDiff.delta_avg_travel_time_min.toFixed(1)} min
                          </div>
                        </div>
                        <div>
                          <div className="text-[9px] font-sans text-[#6d7380]">Transit Share</div>
                          <div
                            className={
                              scenarioDiff.delta_transit_share_pct >= 0
                                ? "text-emerald-400/90"
                                : "text-rose-400/90"
                            }
                          >
                            {scenarioDiff.delta_transit_share_pct >= 0 ? "+" : ""}
                            {scenarioDiff.delta_transit_share_pct.toFixed(1)} pp
                          </div>
                        </div>
                        <div>
                          <div className="text-[9px] font-sans text-[#6d7380]">Car VKT</div>
                          <div
                            className={
                              scenarioDiff.delta_car_vkt_km <= 0
                                ? "text-emerald-400/90"
                                : "text-rose-400/90"
                            }
                          >
                            {scenarioDiff.delta_car_vkt_km >= 0 ? "+" : ""}
                            {Math.round(scenarioDiff.delta_car_vkt_km).toLocaleString()} km
                          </div>
                        </div>
                        <div title="Net discounted transit cost change (negative = farebox surplus)">
                          <div className="text-[9px] font-sans text-[#6d7380]">Net Cost (NPV)</div>
                          <div
                            className={
                              scenarioDiff.delta_npv_net_m <= 0
                                ? "text-emerald-400/90"
                                : "text-[#c7cbd4]"
                            }
                          >
                            {formatUsdM(scenarioDiff.delta_npv_net_m, 0, true)}
                          </div>
                        </div>
                      </div>
                    </div>
                  )}

                  {/* Financial Economics */}
                  {economicsSummary && economicsSummary.lines.length > 0 && (
                    <div className="space-y-1.5 border-t border-white/[0.06] pt-2.5">
                      <SectionHeader
                        title={`Economics · ${economicsSummary.horizon_years}y`}
                        right={
                          econParams.realistic_budget ? (
                            <span
                              className={`font-mono text-[9px] ${
                                economicsSummary.within_budget
                                  ? "text-emerald-400/90"
                                  : "text-rose-400"
                              }`}
                            >
                              {economicsSummary.within_budget ? "In Cap" : "Over Cap"}
                            </span>
                          ) : null
                        }
                      />
                      <div className="grid grid-cols-2 gap-y-1 font-mono text-[10px] tabular-nums">
                        <span className="font-sans text-[#6d7380]">CAPEX</span>
                        <span className="text-right text-[#eceef2]">
                          {formatUsdM(economicsSummary.capex_total_m, 1)}
                        </span>
                        <span className="font-sans text-[#6d7380]">Annual OPEX</span>
                        <span className="text-right text-[#c7cbd4]">
                          {formatUsdM(economicsSummary.annual_opex_m, 1)}/yr
                        </span>
                        {economicsSummary.annual_farebox_m > 0 && (
                          <>
                            <span className="font-sans text-[#6d7380]">Farebox</span>
                            <span className="text-right text-emerald-400/90">
                              -{formatUsdM(economicsSummary.annual_farebox_m, 1)}/yr
                            </span>
                          </>
                        )}
                        <span className="font-sans text-[#6d7380]">Net Subsidy</span>
                        <span
                          className={`text-right ${
                            economicsSummary.net_annual_subsidy_m <= 0
                              ? "text-emerald-400/90"
                              : "text-[#c7cbd4]"
                          }`}
                        >
                          {formatUsdM(economicsSummary.net_annual_subsidy_m, 1)}/yr
                        </span>
                        <span className="font-sans text-[#6d7380]">
                          Net {economicsSummary.horizon_years}y Cost
                        </span>
                        <span
                          className={`text-right font-medium ${
                            economicsSummary.npv_net_cost_m <= 0
                              ? "text-emerald-400/90"
                              : "text-[#eceef2]"
                          }`}
                        >
                          {formatUsdM(economicsSummary.npv_net_cost_m, 1)}
                        </span>
                        <span className="font-sans text-[#6d7380]">Annual CO₂</span>
                        <span
                          className={`text-right ${
                            economicsSummary.annual_co2_saved_tons >= 0
                              ? "text-emerald-400/90"
                              : "text-rose-400/90"
                          }`}
                        >
                          {economicsSummary.annual_co2_saved_tons >= 0 ? "-" : "+"}
                          {Math.abs(economicsSummary.annual_co2_saved_tons / 1000).toFixed(1)} kt/yr
                        </span>
                      </div>
                    </div>
                  )}

                  {/* 24h Equilibrium Metrics */}
                  {simResult && (
                    <div className="space-y-2.5 border-t border-white/[0.06] pt-2.5">
                      <SectionHeader
                        title="24h Equilibrium"
                        right={
                          <span className="font-mono text-[10px] text-[#5e636e] tabular-nums">
                            1:{simResult.agent_scale}
                          </span>
                        }
                      />

                      <div className="grid grid-cols-2 gap-x-3 gap-y-2 font-mono tabular-nums">
                        <div>
                          <div className="font-sans text-[10px] text-[#6d7380]">Avg / P90</div>
                          <div className="text-[13px] font-medium text-[#eceef2]">
                            {simResult.metrics.avg_travel_time_min.toFixed(1)}
                            <span className="text-[#5e636e]"> / </span>
                            <span className="text-[#9499a6]">
                              {simResult.metrics.p90_travel_time_min.toFixed(1)}m
                            </span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10px] text-[#6d7380]">
                            Car / PT / Walk
                          </div>
                          <div className="text-[13px] font-medium text-[#eceef2]">
                            {simResult.metrics.car_share_pct.toFixed(0)}
                            <span className="text-[#5e636e]">/</span>
                            <span className="text-[#eceef2]">
                              {simResult.metrics.transit_share_pct.toFixed(0)}
                            </span>
                            <span className="text-[#5e636e]">/</span>
                            <span className="text-[#9499a6]">
                              {simResult.metrics.walk_share_pct.toFixed(0)}%
                            </span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10px] text-[#6d7380]">Car Speed</div>
                          <div className="text-[13px] font-medium text-[#eceef2]">
                            {simResult.metrics.avg_car_speed_kmh.toFixed(1)}{" "}
                            <span className="text-[10px] text-[#6d7380]">km/h</span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10px] text-[#6d7380]">Delay Index</div>
                          <div
                            className={`text-[13px] font-medium ${
                              simResult.metrics.congestion_index > 1.5
                                ? "text-rose-400/90"
                                : "text-[#eceef2]"
                            }`}
                          >
                            +{(simResult.metrics.congestion_index * 100).toFixed(0)}%
                          </div>
                        </div>
                      </div>

                      <div className="grid grid-cols-2 gap-y-1 border-t border-white/[0.05] pt-2 font-mono text-[10px] tabular-nums">
                        <span className="font-sans text-[#6d7380]">Daily Trips</span>
                        <span className="text-right text-[#c7cbd4]">
                          {simResult.metrics.total_trips.toLocaleString()}
                        </span>
                        <span className="font-sans text-[#6d7380]">Car VKT</span>
                        <span className="text-right text-[#c7cbd4]">
                          {Math.round(simResult.metrics.total_vkt_km).toLocaleString()} km
                        </span>
                        <span className="font-sans text-[#6d7380]">Transit Riders</span>
                        <span className="text-right text-[#eceef2]">
                          {simResult.metrics.transit_trips.toLocaleString()}
                        </span>
                        {simResult.metrics.transit_trips > 0 && (
                          <>
                            <span className="font-sans text-[#6d7380]">PT Avg / Xfers</span>
                            <span className="text-right text-[#c7cbd4]">
                              {simResult.metrics.avg_transit_time_min.toFixed(1)}m ·{" "}
                              {simResult.metrics.avg_transit_transfers.toFixed(2)}
                            </span>
                            <span className="font-sans text-[#6d7380]">Peak Crowding</span>
                            <span className="text-right text-[#c7cbd4]">
                              {(simResult.metrics.peak_crowding_ratio * 100).toFixed(0)}% ·{" "}
                              {simResult.metrics.denied_boardings} denied
                            </span>
                          </>
                        )}
                      </div>

                      <HourlyTrafficChart
                        departures={simResult.metrics.hourly_departures}
                        speeds={simResult.metrics.hourly_avg_speed_kmh}
                      />

                      {simResult.metrics.line_ridership.length > 0 && (
                        <div className="space-y-1 border-t border-white/[0.05] pt-2">
                          <div className="text-[10px] text-[#7a808d]">Line Load</div>
                          {simResult.metrics.line_ridership.slice(0, 6).map((lr) => (
                            <div
                              key={lr.line_id}
                              className="flex items-center justify-between font-mono text-[10px] tabular-nums"
                            >
                              <span className="truncate text-[#c7cbd4]">{lr.name}</span>
                              <span className="shrink-0 text-[#9499a6]">
                                {lr.daily_boardings.toLocaleString()} ·{" "}
                                <span
                                  className={
                                    lr.peak_load_factor > 1.0
                                      ? "text-rose-400"
                                      : "text-[#eceef2]"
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

                  {/* Collapsible Engine Timings & Graph Metadata */}
                  {activeCity && (
                    <div className="border-t border-white/[0.06] pt-2">
                      <button
                        type="button"
                        onClick={() => setTimingsOpen(!timingsOpen)}
                        className="flex w-full items-center justify-between text-[11px] text-[#6d7380] hover:text-[#c7cbd4] transition-colors"
                      >
                        <span className="flex items-center gap-1">
                          {timingsOpen ? (
                            <ChevronDown className="h-3 w-3" strokeWidth={1.5} />
                          ) : (
                            <ChevronRight className="h-3 w-3" strokeWidth={1.5} />
                          )}
                          Telemetry
                        </span>
                        <span className="font-mono text-[10px] tabular-nums">
                          {(activeCity.stats.num_edges / 1000).toFixed(0)}k edges
                        </span>
                      </button>

                      {timingsOpen && (
                        <div className="mt-1.5 grid grid-cols-2 gap-y-0.5 font-mono text-[10px] text-[#7a808d] tabular-nums">
                          <span>Nodes / Edges</span>
                          <span className="text-right text-[#c7cbd4]">
                            {(activeCity.stats.num_nodes / 1000).toFixed(1)}k /{" "}
                            {(activeCity.stats.num_edges / 1000).toFixed(1)}k
                          </span>
                          <span>Elevation</span>
                          <span className="text-right text-[#c7cbd4]">
                            {activeCity.stats.min_elev_m.toFixed(0)}–
                            {activeCity.stats.max_elev_m.toFixed(0)}m
                          </span>
                          {simResult && (
                            <>
                              <span>Gridlock Rel.</span>
                              <span className="text-right text-[#c7cbd4]">
                                {simResult.metrics.gridlock_releases.toLocaleString()}
                              </span>
                            </>
                          )}
                          {(simResult ? simResult.timings : activeCity.timings).map((t) => (
                            <div
                              key={t.stage}
                              className="col-span-2 flex justify-between text-[#6d7380]"
                            >
                              <span>{t.stage}</span>
                              <span className="text-[#9499a6]">{t.duration_ms.toFixed(1)} ms</span>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  )}
                </>
              )}
            </div>
          </aside>
        ) : null}
      </div>

      {/* Bottom Stack: Inspector Card + Cross-Section + NLE Timeline + Quiet Telemetry Footer */}
      <div className="flex flex-col gap-2">
        {(selectLinkResult || inspectedStop || inspectedAgent) && (
          <div className="flex justify-center">
            {selectLinkResult && (
              <div className="takt-panel pointer-events-auto w-full max-w-[460px] rounded-[8px] border-l-2 border-l-amber-400/80 p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.06] pb-1.5">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="font-medium text-[#eceef2] truncate">
                      {selectLinkResult.road_class} Link #{selectLinkResult.edge_id}
                    </span>
                    <span className="font-mono text-[10px] text-[#5e636e] tabular-nums">
                      {selectLinkResult.compute_ms.toFixed(0)} ms
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={clearSelectLink}
                    className="takt-btn-ghost rounded p-0.5"
                  >
                    <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono tabular-nums">
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">24h Vehicles</div>
                    <div className="text-[12px] font-medium text-[#eceef2]">
                      {selectLinkResult.daily_vehicles.toLocaleString()}
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">Peak Delay</div>
                    <div className="text-[12px] font-medium text-rose-400/90">
                      {(selectLinkResult.peak_congestion_ratio * 100).toFixed(0)}%
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">OD Flows</div>
                    <div className="text-[12px] font-medium text-[#c7cbd4]">
                      {selectLinkResult.top_od_pairs.length} pairs
                    </div>
                  </div>
                </div>
                {selectLinkResult.suggested_corridor_lonlat.length >= 2 && (
                  <div className="mt-2.5 flex items-center justify-end gap-1.5 border-t border-white/[0.06] pt-2">
                    <button
                      type="button"
                      onClick={() => void buildLineFromSelectLink("Tram")}
                      className="takt-btn-secondary flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-medium"
                    >
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{ backgroundColor: MODE_DOT_COLORS.Tram }}
                      />
                      Build Tram
                    </button>
                    <button
                      type="button"
                      onClick={() => void buildLineFromSelectLink("Metro")}
                      className="takt-btn-primary flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-medium"
                    >
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{ backgroundColor: MODE_DOT_COLORS.Metro }}
                      />
                      Build Metro
                    </button>
                  </div>
                )}
              </div>
            )}

            {inspectedStop && activeCity && (
              <div className="takt-panel pointer-events-auto w-full max-w-[420px] rounded-[8px] border-l-2 border-l-white/40 p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.06] pb-1.5">
                  <div className="flex items-center gap-2 min-w-0">
                    <span
                      className="h-2 w-2 shrink-0 rounded-full"
                      style={{ backgroundColor: MODE_DOT_COLORS[inspectedStop.mode] ?? "#eceef2" }}
                    />
                    <span className="truncate font-medium text-[#eceef2]">
                      {inspectedStop.name}
                    </span>
                    <span className="font-mono text-[10px] text-[#6d7380]">
                      {inspectedStop.mode}
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => inspectTransitStop(null)}
                    className="takt-btn-ghost rounded p-0.5"
                  >
                    <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono tabular-nums">
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">Depth</div>
                    <div className="text-[12px] font-medium text-[#eceef2]">
                      {inspectedStop.depth_m > 0.5
                        ? `-${inspectedStop.depth_m.toFixed(0)}m`
                        : "Street"}
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">Access</div>
                    <div className="text-[12px] font-medium text-[#c7cbd4]">
                      {Math.round(inspectedStop.vertical_access_s)}s
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[#6d7380]">Lines</div>
                    <div className="truncate text-[12px] font-medium text-[#c7cbd4]">
                      {transitSnapshot?.lines
                        .filter((l) => l.stop_ids.includes(inspectedStop.id))
                        .map((l) => l.name)
                        .join(", ") || "—"}
                    </div>
                  </div>
                </div>
                <div className="mt-2.5 flex justify-end border-t border-white/[0.06] pt-2">
                  <button
                    type="button"
                    onClick={() => {
                      const proj = activeCity.meta.proj;
                      const lon = proj.origin.lon + inspectedStop.x / proj.meters_per_deg_lon;
                      const lat = proj.origin.lat + inspectedStop.y / proj.meters_per_deg_lat;
                      void computeIsochroneAt(lon, lat);
                    }}
                    className="takt-btn-primary rounded-[5px] px-2.5 py-1 text-[11px] font-medium"
                  >
                    15/30/45m Catchment
                  </button>
                </div>
              </div>
            )}

            {inspectedAgent && (
              <div className="takt-panel pointer-events-auto w-full max-w-[460px] rounded-[8px] border-l-2 border-l-sky-400/80 p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.06] pb-1.5">
                  <div className="flex items-center gap-2 font-mono tabular-nums">
                    <span className="font-medium text-[#eceef2]">
                      Agent #{inspectedAgent.agent_id}
                    </span>
                    <span className="text-[10px] text-[#7a808d]">
                      {inspectedAgent.primary_mode} ·{" "}
                      {inspectedAgent.total_daily_travel_min.toFixed(1)} min/day
                    </span>
                  </div>
                  <div className="flex items-center gap-1">
                    <button
                      type="button"
                      onClick={() => setFollowAgent(!followAgent)}
                      className={`flex items-center gap-1 rounded-[5px] px-2 py-0.5 text-[10px] font-medium transition-colors ${
                        followAgent ? "takt-btn-primary" : "takt-btn-secondary"
                      }`}
                    >
                      <Navigation className="h-2.5 w-2.5" strokeWidth={1.6} />
                      {followAgent ? "Following" : "Follow"}
                    </button>
                    <button
                      type="button"
                      onClick={clearInspectedAgent}
                      className="takt-btn-ghost rounded p-0.5"
                    >
                      <X className="h-3.5 w-3.5" strokeWidth={1.5} />
                    </button>
                  </div>
                </div>
                <div className="mt-2 max-h-28 divide-y divide-white/[0.05] overflow-y-auto font-mono text-[10px] tabular-nums">
                  {inspectedAgent.legs.map((leg) => {
                    const hh = String(Math.floor(leg.departure_s / 3600) % 24).padStart(2, "0");
                    const mm = String(Math.floor((leg.departure_s % 3600) / 60)).padStart(2, "0");
                    const active = leg.trip_id === inspectedAgent.selected_trip_id;
                    return (
                      <button
                        key={leg.trip_id}
                        type="button"
                        onClick={() => selectAgentLeg(leg.trip_id, leg.departure_s)}
                        className={`flex w-full items-center justify-between px-2 py-1 text-left transition-colors ${
                          active
                            ? "bg-white/[0.08] text-[#eceef2]"
                            : "text-[#8b909a] hover:bg-white/[0.04] hover:text-[#eceef2]"
                        }`}
                      >
                        <span>
                          {hh}:{mm} · {leg.purpose}
                        </span>
                        <span>
                          {leg.mode} · {leg.distance_km.toFixed(1)} km ·{" "}
                          <strong className="text-[#eceef2]">{leg.duration_min.toFixed(1)}m</strong>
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

        {/* Ultra-quiet bottom telemetry strip */}
        <div className="flex items-center justify-between gap-2 pr-10">
          <div className="pointer-events-auto flex h-6 items-center gap-2 rounded-[5px] border border-white/[0.06] bg-[#0b0c0e]/85 px-2.5 font-mono text-[10px] text-[#7a808d] tabular-nums backdrop-blur-md">
            {hoverInfo ? (
              <>
                <span className="text-[#9499a6]">
                  {hoverInfo.lat.toFixed(4)}, {hoverInfo.lon.toFixed(4)}
                </span>
                <span className="text-white/15">·</span>
                <span>{hoverInfo.elev_m.toFixed(0)} m</span>
                <span className="text-white/15">·</span>
                <span className={hoverInfo.slope_pct > 6 ? "text-rose-400" : "text-[#9499a6]"}>
                  {hoverInfo.slope_pct.toFixed(1)}%
                </span>
              </>
            ) : (
              <span className="text-[#5e636e]">
                {activeCity
                  ? simResult
                    ? "Space play · X x-ray · Click road / station / vehicle"
                    : "Run 24h to simulate · X x-ray"
                  : "Select a city to begin"}
              </span>
            )}
          </div>

          {activeCity && (
            <div className="pointer-events-auto hidden md:flex h-6 items-center gap-2.5 rounded-[5px] border border-white/[0.06] bg-[#0b0c0e]/85 px-2.5 font-mono text-[10px] text-[#7a808d] backdrop-blur-md">
              {colorMode === "delta" ? (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" /> Relief
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-zinc-500" /> Flat
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-rose-400" /> Worse
                  </span>
                </>
              ) : colorMode === "congestion" ? (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" /> Free
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> Slow
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-rose-400" /> Jam
                  </span>
                </>
              ) : colorMode === "grade" ? (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" /> &lt;3%
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> 3–7%
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-rose-400" /> &gt;7%
                  </span>
                </>
              ) : (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-pink-400" /> Hwy
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> Pri
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-sky-400" /> Sec
                  </span>
                </>
              )}
              {layers.h3Hexes && simResult && (
                <>
                  <span className="text-white/15">·</span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> Housing
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-cyan-400" /> Jobs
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
