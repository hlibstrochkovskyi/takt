import {
  AlertTriangle,
  ArrowDownToLine,
  ChevronDown,
  ChevronRight,
  Download,
  Eye,
  EyeOff,
  Layers,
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
import { useEffect, useRef, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import type { DemandBrushKind, EditorTool, TransitMode } from "../ipc/types";
import { useAppStore } from "../store/appStore";
import { formatUsdM } from "../utils/format";
import { CityCatalogContent, CitySwitcher } from "./CitySwitcher";
import { PlaceSearch } from "./PlaceSearch";
import { CrossSectionPanel } from "./CrossSectionPanel";
import { OptimizerDock } from "./OptimizerDock";
import { TimelineDock } from "./TimelineDock";
import {
  ConfirmButton,
  MODE_COLORS as MODE_DOT_COLORS,
  PrecisionSlider,
  SectionHeader,
  SegmentedControl,
  ToggleSwitch,
} from "./ui";

function HourlyTrafficChart({
  departures,
  speeds,
  currentHour,
}: {
  departures: number[];
  speeds: number[];
  currentHour: number;
}) {
  const maxDep = Math.max(1, ...departures);
  const activeSpeeds = speeds.filter((s, i) => s > 0 && (departures[i] ?? 0) > 0);
  const truePeakSpd = activeSpeeds.length > 0 ? Math.max(...activeSpeeds) : 0;
  const scaleSpd = Math.max(10, truePeakSpd);
  const w = 240;
  const h = 58;
  const slotW = w / 24;
  const barW = slotW - 1.5;

  const speedSegments: string[] = [];
  let currentSeg: string[] = [];
  for (let i = 0; i < speeds.length; i++) {
    const s = speeds[i] ?? 0;
    const dep = departures[i] ?? 0;
    if (s > 0 && dep > 0) {
      const x = (i + 0.5) * slotW;
      const y = h - 4 - (s / scaleSpd) * (h - 10);
      currentSeg.push(`${x.toFixed(1)},${y.toFixed(1)}`);
    } else if (currentSeg.length > 0) {
      speedSegments.push(currentSeg.join(" "));
      currentSeg = [];
    }
  }
  if (currentSeg.length > 0) {
    speedSegments.push(currentSeg.join(" "));
  }

  const cursorX = (Math.max(0, Math.min(23, currentHour)) + 0.5) * slotW;

  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between text-[10.5px]">
        <span className="text-[var(--takt-text-2)]">24h Departures &amp; Speed</span>
        <span className="font-mono text-[var(--takt-text)] tabular-nums">
          {truePeakSpd > 0 ? `${truePeakSpd.toFixed(0)} km/h peak` : "—"}
        </span>
      </div>
      <div className="rounded-[5px] border border-white/[0.08] bg-[var(--takt-well)] px-1.5 py-1">
        <svg
          viewBox={`0 0 ${w} ${h}`}
          preserveAspectRatio="none"
          className="h-14 w-full block"
          aria-label="Hourly departures and average car speed"
        >
          {/* Current time cursor */}
          <line
            x1={cursorX}
            y1={0}
            x2={cursorX}
            y2={h}
            stroke="rgba(238, 240, 244, 0.25)"
            strokeWidth={1}
            strokeDasharray="2 2"
          />
          {departures.map((d, i) => {
            const bh = (d / maxDep) * (h - 8);
            const active = i === currentHour;
            return (
              <rect
                key={i}
                x={i * slotW + 0.75}
                y={h - 2 - bh}
                width={barW}
                height={bh}
                rx={1}
                fill={active ? "rgba(238, 240, 244, 0.34)" : "rgba(238, 240, 244, 0.16)"}
              />
            );
          })}
          {speedSegments.map((pts, idx) => (
            <polyline
              key={idx}
              fill="none"
              stroke="#eef0f4"
              strokeWidth={1.4}
              vectorEffect="non-scaling-stroke"
              strokeLinecap="round"
              strokeLinejoin="round"
              points={pts}
            />
          ))}
        </svg>
      </div>
      <div className="flex items-center justify-between font-mono text-[9.5px] text-[var(--takt-text-3)] tabular-nums">
        <span>00h</span>
        <span>06h</span>
        <span>12h</span>
        <span>18h</span>
        <span>23h</span>
      </div>
      <div className="flex items-center justify-between text-[10px] text-[var(--takt-text-3)]">
        <span className="flex items-center gap-1">
          <span className="inline-block h-2 w-2 rounded-[1px] bg-white/25" />
          Flow (max {maxDep.toLocaleString()}/h)
        </span>
        <span className="flex items-center gap-1">
          <span className="inline-block h-[1.5px] w-3 bg-[var(--takt-chalk)]" />
          Speed (km/h)
        </span>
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

const LAYER_ROWS = [
  ["roads", "Roads"],
  ["transit", "Transit"],
  ["buildings3d", "Buildings 3D"],
  ["agents", "Vehicles"],
  ["isochrone", "Isochrone"],
  ["desireLines", "Desire Arcs"],
  ["h3Hexes", "H3 Demand"],
  ["gateways", "Gateways"],
  ["water", "Water"],
] as const;

export function HudOverlay() {
  const [cityMenuOpen, setCityMenuOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [layersMenuOpen, setLayersMenuOpen] = useState(false);
  const [issuesOpen, setIssuesOpen] = useState(false);
  const [timingsOpen, setTimingsOpen] = useState(false);
  const layersWrapRef = useRef<HTMLDivElement | null>(null);
  const layersTriggerRef = useRef<HTMLButtonElement | null>(null);

  const {
    activeCity,
    simResult,
    simTimeSec,
    simStale,
    isSimulating,
    simProgress,
    simPopulation,
    simIters,
    pointQueues,
    setPointQueues,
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
    isImportingOsm,
    isOptimizing,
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
    importOsmTransit,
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
      simTimeSec: s.simTimeSec,
      simStale: s.simStale,
      isSimulating: s.isSimulating,
      simProgress: s.simProgress,
      simPopulation: s.simPopulation,
      simIters: s.simIters,
      pointQueues: s.pointQueues,
      setPointQueues: s.setPointQueues,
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
      isImportingOsm: s.isImportingOsm,
      isOptimizing: s.isOptimizing,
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
      importOsmTransit: s.importOsmTransit,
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

  // Close popovers when entering bbox drag mode
  useEffect(() => {
    if (selectionMode) {
      setCityMenuOpen(false);
      setSearchOpen(false);
      setLayersMenuOpen(false);
    }
  }, [selectionMode]);

  // Dismiss Layers popover on outside click or Escape
  useEffect(() => {
    if (!layersMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (layersWrapRef.current && !layersWrapRef.current.contains(e.target as Node)) {
        setLayersMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setLayersMenuOpen(false);
        layersTriggerRef.current?.focus();
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [layersMenuOpen]);

  // Keep MapLibre zoom/compass controls clear of the right inspector
  useEffect(() => {
    const rightOffset = activeCity && rightPanelOpen ? "316px" : "10px";
    document.documentElement.style.setProperty("--takt-map-ctrl-right", rightOffset);
    return () => {
      document.documentElement.style.setProperty("--takt-map-ctrl-right", "10px");
    };
  }, [activeCity, rightPanelOpen]);

  const rawBrushedPop = demandBrushes.reduce(
    (acc, b) => acc + Math.round(Math.max(0, b.brush.added_residents)),
    0,
  );
  const appliedBrushedPop = Math.min(2_000_000, simPopulation + rawBrushedPop) - simPopulation;
  const brushedCapped = simPopulation + rawBrushedPop > 2_000_000;
  const isDemandViewOn = layers.h3Hexes && layers.desireLines && h3Metric === "balance";
  const currentHour = Math.min(23, Math.floor(simTimeSec / 3600));
  const activeLayerCount = LAYER_ROWS.filter(([k]) => layers[k]).length;

  return (
    <div className="pointer-events-none fixed inset-0 z-10 flex flex-col justify-between p-2.5">
      {/* Floating Map Entity Hover Tooltip */}
      {hoveredEntity && (
        <div
          className="takt-popover pointer-events-none fixed z-50 max-w-[244px] rounded-[6px] px-2.5 py-1.5 text-[11px]"
          style={{
            left: Math.min(hoveredEntity.x + 14, window.innerWidth - 260),
            top: Math.max(54, hoveredEntity.y - 12),
          }}
        >
          <div className="font-semibold text-[var(--takt-text)]">{hoveredEntity.title}</div>
          <div className="font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
            {hoveredEntity.subtitle}
          </div>
          {hoveredEntity.detail && (
            <div className="mt-0.5 text-[10.5px] text-[var(--takt-text-3)]">
              {hoveredEntity.detail}
            </div>
          )}
        </div>
      )}

      {/* Unified Single-Row Top Workbench Bar (relative z-30 so popovers always layer above inspectors) */}
      <header className="takt-panel relative z-30 pointer-events-auto flex h-10 shrink-0 items-center justify-between gap-1.5 rounded-[8px] px-2">
        {/* Left: Sidebar Toggle + TAKT Wordmark + City Switcher */}
        <div className="flex items-center gap-1 min-w-0">
          <button
            type="button"
            aria-label={leftPanelOpen ? "Hide left inspector" : "Show left inspector"}
            aria-pressed={leftPanelOpen}
            onClick={() => setLeftPanelOpen(!leftPanelOpen)}
            className={`takt-btn-ghost flex h-7 w-7 items-center justify-center rounded-[6px] ${
              leftPanelOpen ? "text-[var(--takt-text)]" : "text-[var(--takt-text-3)]"
            }`}
            title={leftPanelOpen ? "Hide left inspector" : "Show left inspector"}
          >
            <PanelLeft className="h-3.5 w-3.5" strokeWidth={1.6} />
          </button>

          <span className="px-1 text-[11px] font-semibold tracking-[0.16em] text-[var(--takt-text)] uppercase select-none">
            Takt
          </span>

          <span className="h-3.5 w-[1px] bg-white/[0.09]" />

          <CitySwitcher
            open={cityMenuOpen}
            setOpen={(v) => {
              setCityMenuOpen(v);
              if (v) {
                setLayersMenuOpen(false);
                setSearchOpen(false);
              }
            }}
            leftPanelOpen={leftPanelOpen}
            onOpenLauncher={() => setLeftPanelOpen(true)}
          />

          <PlaceSearch
            open={searchOpen}
            setOpen={(v) => {
              setSearchOpen(v);
              if (v) {
                setCityMenuOpen(false);
                setLayersMenuOpen(false);
              }
            }}
          />
        </div>

        {/* Center: Compact Segmented Tool Rail */}
        {activeCity && (
          <div
            role="toolbar"
            aria-label="Map editing tools"
            className="flex items-center gap-0.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-0.5"
          >
            {TOOL_ITEMS.map(({ tool, label, dotColor }) => {
              const active = editorTool === tool;
              return (
                <button
                  key={tool}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setEditorTool(tool)}
                  className={`flex h-6 items-center gap-1 rounded-[5px] px-1.5 xl:px-2 text-[11px] font-medium whitespace-nowrap transition-colors duration-100 ${
                    active
                      ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
                      : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
                  }`}
                >
                  {dotColor && (
                    <span
                      className="h-1.5 w-1.5 rounded-full shrink-0"
                      style={{ backgroundColor: dotColor, opacity: active ? 1 : 0.7 }}
                    />
                  )}
                  {label}
                </button>
              );
            })}
          </div>
        )}

        {/* Right: View Controls & Layers Popover */}
        <div className="flex items-center gap-1 shrink-0">
          {selectionMode && (
            <button
              type="button"
              onClick={() => setSelectionMode(false)}
              className="takt-btn-primary flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-semibold"
              title="Cancel area selection (Esc)"
            >
              Selecting…
              <X className="h-3 w-3" strokeWidth={1.8} />
            </button>
          )}

          {activeCity && (
            <>
              {/* Dedicated Layers & Road Overlay Popover */}
              <div ref={layersWrapRef} className="relative">
                <button
                  ref={layersTriggerRef}
                  type="button"
                  aria-expanded={layersMenuOpen}
                  aria-haspopup="dialog"
                  onClick={() => {
                    const next = !layersMenuOpen;
                    setLayersMenuOpen(next);
                    if (next) {
                      setCityMenuOpen(false);
                      setSearchOpen(false);
                    }
                  }}
                  className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors ${
                    layersMenuOpen
                      ? "border border-white/25 bg-[var(--takt-active)] text-[var(--takt-text)]"
                      : "takt-btn-ghost text-[var(--takt-text-2)]"
                  }`}
                  title="Map layers and road overlay mode"
                >
                  <Layers className="h-3.5 w-3.5" strokeWidth={1.6} />
                  <span className="hidden lg:inline">Layers</span>
                </button>

                {layersMenuOpen && (
                  <div
                    role="dialog"
                    aria-label="Map layers"
                    className="takt-popover absolute right-0 top-[calc(100%+8px)] z-50 w-[264px] space-y-2.5 rounded-[8px] p-3"
                  >
                    <SectionHeader
                      title="Map Layers"
                      right={
                        <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                          {activeLayerCount}/{LAYER_ROWS.length}
                        </span>
                      }
                    />

                    <SegmentedControl
                      size="xs"
                      ariaLabel="Road color overlay"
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

                    <div className="grid grid-cols-2 gap-x-2 gap-y-0.5">
                      {LAYER_ROWS.map(([key, label]) => {
                        const on = layers[key];
                        return (
                          <button
                            key={key}
                            type="button"
                            aria-pressed={on}
                            onClick={() => toggleLayer(key)}
                            className={`flex items-center justify-between rounded-[4px] px-1.5 py-1 text-[11px] transition-colors hover:bg-white/[0.06] ${
                              on ? "text-[var(--takt-text)]" : "text-[var(--takt-text-3)]"
                            }`}
                          >
                            <span className="truncate">{label}</span>
                            {on ? (
                              <Eye
                                className="h-3 w-3 shrink-0 text-[var(--takt-text-2)]"
                                strokeWidth={1.6}
                              />
                            ) : (
                              <EyeOff
                                className="h-3 w-3 shrink-0 text-[var(--takt-text-disabled)]"
                                strokeWidth={1.5}
                              />
                            )}
                          </button>
                        );
                      })}
                    </div>

                    {layers.h3Hexes && simResult && (
                      <div className="border-t border-white/[0.07] pt-2">
                        <SegmentedControl
                          size="xs"
                          ariaLabel="H3 demand tower metric"
                          value={h3Metric}
                          onChange={setH3Metric}
                          options={[
                            { value: "balance", label: "H/J Split" },
                            { value: "residents", label: "Housing" },
                            { value: "jobs", label: "Jobs" },
                          ]}
                        />
                      </div>
                    )}
                  </div>
                )}
              </div>

              <button
                type="button"
                aria-pressed={layers.xray}
                onClick={() => toggleLayer("xray")}
                className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors ${
                  layers.xray
                    ? "border border-white/25 bg-[var(--takt-active)] text-[var(--takt-text)]"
                    : "takt-btn-ghost text-[var(--takt-text-2)]"
                }`}
                title="Toggle subterranean X-Ray view (X)"
              >
                <ArrowDownToLine className="h-3.5 w-3.5" strokeWidth={1.6} />
                <span className="hidden lg:inline">X-Ray</span>
              </button>

              <button
                type="button"
                aria-pressed={isDemandViewOn}
                disabled={!simResult || simStale}
                onClick={toggleDemandView}
                className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors disabled:opacity-35 ${
                  isDemandViewOn
                    ? "border border-white/25 bg-[var(--takt-active)] text-[var(--takt-text)]"
                    : "takt-btn-ghost text-[var(--takt-text-2)]"
                }`}
                title="Toggle 3D H3 Housing/Jobs towers and desire arcs"
              >
                Demand
              </button>

              {pinnedBaselineName ? (
                <div className="flex h-7 items-center rounded-[6px] border border-white/[0.16] bg-white/[0.06] text-[var(--takt-text)]">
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
                    aria-label={`Unpin ${pinnedBaselineName}`}
                    onClick={() => void clearBaselineA()}
                    className="flex h-full items-center border-l border-white/[0.09] px-1.5 text-[var(--takt-text-3)] hover:text-white"
                    title={`Unpin ${pinnedBaselineName}`}
                  >
                    <X className="h-3 w-3" strokeWidth={1.6} />
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  disabled={!simResult || simStale}
                  onClick={() => void pinCurrentAsBaselineA()}
                  className="takt-btn-ghost flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium disabled:opacity-35"
                  title="Pin current 24h simulation as Baseline A"
                >
                  <Pin className="h-3 w-3" strokeWidth={1.6} />
                  <span className="hidden xl:inline">Pin A</span>
                </button>
              )}

              <button
                type="button"
                aria-label="Export HTML Case Study Report"
                disabled={!simResult || simStale}
                onClick={() => void exportCaseStudyReport()}
                className="takt-btn-ghost flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium disabled:opacity-35"
                title="Export HTML Case Study Report"
              >
                <Download className="h-3.5 w-3.5" strokeWidth={1.6} />
                <span className="hidden xl:inline">Export</span>
              </button>

              <span className="h-3.5 w-[1px] bg-white/[0.09]" />

              <button
                type="button"
                aria-label={rightPanelOpen ? "Hide right inspector" : "Show right inspector"}
                aria-pressed={rightPanelOpen}
                onClick={() => setRightPanelOpen(!rightPanelOpen)}
                className={`takt-btn-ghost flex h-7 w-7 items-center justify-center rounded-[6px] ${
                  rightPanelOpen ? "text-[var(--takt-text)]" : "text-[var(--takt-text-3)]"
                }`}
                title={rightPanelOpen ? "Hide right inspector" : "Show right inspector"}
              >
                <PanelRight className="h-3.5 w-3.5" strokeWidth={1.6} />
              </button>
            </>
          )}
        </div>
      </header>

      {/* Non-shifting Floating Overlay Layer for Toasts & Active Tool Strip */}
      <div className="pointer-events-none absolute inset-x-0 top-[56px] z-20 flex flex-col items-center gap-1.5 px-3">
        {isBrowserPreview && (
          <div className="takt-popover pointer-events-auto flex items-center gap-2 rounded-[6px] px-3 py-1.5 text-[11px] text-[var(--takt-text-2)]">
            <span>
              Browser preview — run{" "}
              <code className="rounded bg-white/[0.08] px-1 py-0.5 font-mono text-[10.5px] text-[var(--takt-text)]">
                npm run tauri dev
              </code>{" "}
              for the native Rust engine.
            </span>
          </div>
        )}

        {error && (
          <div
            role="alert"
            className="takt-popover pointer-events-auto flex max-w-lg items-start gap-2 rounded-[6px] border-rose-500/40 bg-[#1e1215]/96 px-3 py-2 text-[11px] text-rose-100"
          >
            <AlertTriangle
              className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400"
              strokeWidth={1.6}
            />
            <span className="break-words">{error}</span>
            <button
              type="button"
              aria-label="Dismiss error"
              onClick={clearError}
              className="ml-2 rounded p-0.5 text-rose-200/80 hover:text-white shrink-0"
            >
              <X className="h-3.5 w-3.5" strokeWidth={1.6} />
            </button>
          </div>
        )}

        {activeCity && editorTool !== "inspect" && (
          <div className="takt-popover pointer-events-auto flex h-9 items-center gap-2.5 rounded-[7px] px-3 text-[11px]">
            {editorTool.startsWith("draw_") && (
              <>
                <span className="text-[var(--takt-text)] font-medium tabular-nums">
                  Place ≥2 stops · {draftWaypoints.length} placed
                </span>
                {(editorTool === "draw_tram" || editorTool === "draw_brt") && (
                  <>
                    <span className="h-3.5 w-[1px] bg-white/[0.09]" />
                    <ToggleSwitch
                      checked={editorTool === "draw_brt" || draftDedicatedLane}
                      disabled={editorTool === "draw_brt"}
                      onChange={setDraftDedicatedLane}
                      label="Exclusive"
                    />
                    <ToggleSwitch
                      checked={draftTspEnabled}
                      onChange={setDraftTspEnabled}
                      label="Signal Priority"
                    />
                  </>
                )}
                <span className="h-3.5 w-[1px] bg-white/[0.09]" />
                <span title="Keep this line locked when running the optimizer">
                  <ToggleSwitch
                    checked={draftLocked}
                    onChange={setDraftLocked}
                    label="Lock"
                  />
                </span>
                <button
                  type="button"
                  aria-label="Undo last stop"
                  disabled={draftWaypoints.length === 0}
                  onClick={undoDraftWaypoint}
                  className="takt-btn-secondary flex h-6 w-6 items-center justify-center rounded-[5px] disabled:opacity-35"
                  title="Undo stop (Backspace)"
                >
                  <Undo2 className="h-3 w-3" strokeWidth={1.6} />
                </button>
                <button
                  type="button"
                  disabled={draftWaypoints.length < 2}
                  onClick={() => void commitDraftLine()}
                  className="takt-btn-primary h-6 rounded-[5px] px-2.5 text-[11px] font-semibold disabled:opacity-35"
                >
                  Build
                </button>
                <button
                  type="button"
                  aria-label="Cancel drawing"
                  onClick={() => {
                    clearDraftWaypoints();
                    setEditorTool("inspect");
                  }}
                  className="takt-btn-ghost rounded p-1"
                  title="Cancel (Esc)"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                </button>
              </>
            )}

            {editorTool === "place_depot" && (
              <>
                <span className="text-[var(--takt-text-2)]">Place depot:</span>
                <div className="w-52">
                  <SegmentedControl
                    size="xs"
                    ariaLabel="Depot transit mode"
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
                  aria-label="Exit depot tool"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                </button>
              </>
            )}

            {editorTool === "brush_demand" && (
              <>
                <div className="w-44">
                  <SegmentedControl
                    size="xs"
                    ariaLabel="Demand brush type"
                    value={demandBrushKind}
                    onChange={(k) => setDemandBrushKind(k as DemandBrushKind)}
                    options={[
                      { value: "residents", label: "+Housing", dotColor: "#f59e0b" },
                      { value: "jobs", label: "+Jobs", dotColor: "#22d3ee" },
                      { value: "mixed", label: "+Mixed", dotColor: "#a78bfa" },
                    ]}
                  />
                </div>
                <div className="flex items-center gap-1.5 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
                  <span>{demandBrushRadiusM}m</span>
                  <input
                    type="range"
                    aria-label="Brush radius meters"
                    min={200}
                    max={1200}
                    step={50}
                    value={demandBrushRadiusM}
                    onChange={(e) => setDemandBrushRadiusM(Number(e.target.value))}
                    className="takt-range takt-range-rail w-16"
                  />
                </div>
                <div className="flex items-center gap-1.5 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
                  <span>{demandBrushIntensity.toFixed(1)}×</span>
                  <input
                    type="range"
                    aria-label="Brush intensity multiplier"
                    min={1.0}
                    max={5.0}
                    step={0.5}
                    value={demandBrushIntensity}
                    onChange={(e) => setDemandBrushIntensity(Number(e.target.value))}
                    className="takt-range takt-range-rail w-14"
                  />
                </div>
                {demandBrushes.length > 0 && (
                  <button
                    type="button"
                    onClick={() => void clearAllDemandBrushes()}
                    className="takt-btn-secondary h-6 rounded-[5px] px-2 text-[10.5px] text-rose-300"
                  >
                    Clear ({demandBrushes.length})
                  </button>
                )}
                <button
                  type="button"
                  aria-label="Exit brush tool"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                </button>
              </>
            )}

            {editorTool === "isochrone" && (
              <>
                <span className="text-[var(--takt-text-2)]">
                  Click map for 15/30/45m reachability:
                </span>
                <div className="w-28">
                  <SegmentedControl
                    size="xs"
                    ariaLabel="Reachability transport mode"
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
                  aria-label="Exit reachability tool"
                  onClick={() => setEditorTool("inspect")}
                  className="takt-btn-ghost rounded p-1"
                >
                  <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                </button>
              </>
            )}
          </div>
        )}
      </div>

      {/* Middle Row: Left & Right Inspectors (never pushed down by floating overlays) */}
      <div className="my-2 flex flex-1 items-start justify-between gap-2.5 overflow-hidden">
        {/* Left Panel: Clean Startup Launcher (no city) OR Simulation + Network Inspector */}
        {leftPanelOpen ? (
          !activeCity ? (
            <div className="takt-panel pointer-events-auto flex max-h-full w-[308px] flex-col overflow-y-auto rounded-[8px] p-3">
              <div className="mb-2.5 border-b border-white/[0.07] pb-2">
                <div className="text-[12px] font-semibold text-[var(--takt-text)]">Open City</div>
              </div>
              <CityCatalogContent />
            </div>
          ) : (
            <aside className="takt-panel pointer-events-auto flex max-h-full w-[268px] flex-col gap-3 overflow-y-auto rounded-[8px] p-3">
              {/* Simulation Section */}
              <div className="space-y-2.5">
                <SectionHeader
                  title="Simulation"
                  right={
                    simStale ? (
                      <span className="font-mono text-[10px] font-medium text-amber-300">
                        Outdated
                      </span>
                    ) : null
                  }
                />

                <div className="space-y-2">
                  <PrecisionSlider
                    label="Population"
                    value={simPopulation}
                    min={5_000}
                    max={2_000_000}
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
                          className="rounded-[4px] bg-white/[0.07] px-1 py-0.5 text-[10px] text-[var(--takt-text-2)] hover:text-[var(--takt-text)]"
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
                            className="ml-1 text-amber-300"
                            title={
                              brushedCapped
                                ? "Added by brushes (capped at 2M)"
                                : "Added by demand brushes"
                            }
                          >
                            +{(appliedBrushedPop / 1000).toFixed(1)}k
                          </span>
                        )}
                      </>
                    }
                  />

                  <div className="flex items-center justify-between text-[11px] text-[var(--takt-text-2)]">
                    Road queues
                    <div className="flex rounded-md border border-white/10 bg-[var(--takt-well)] p-0.5">
                      {[true, false].map((point) => (
                        <button
                          key={String(point)}
                          type="button"
                          aria-pressed={pointQueues === point}
                          title={point ? "Capacity-limited flow with unlimited queue storage" : "Full streets can block upstream intersections"}
                          onClick={() => setPointQueues(point)}
                          className={`rounded px-2 py-1 ${pointQueues === point ? "bg-white/10 text-[var(--takt-text)]" : ""}`}
                        >
                          {point ? "Point" : "Spillback"}
                        </button>
                      ))}
                    </div>
                  </div>

                  <PrecisionSlider
                    label="Iterations"
                    valueDisplay={`${simIters} iter`}
                    value={simIters}
                    min={1}
                    max={10}
                    step={1}
                    onChange={setSimIters}
                  />

                  <PrecisionSlider
                    label="Rendered Agents"
                    valueDisplay={`${(maxVisualTrips / 1000).toFixed(0)}k`}
                    value={maxVisualTrips}
                    min={12_000}
                    max={150_000}
                    step={6_000}
                    onChange={setMaxVisualTrips}
                  />
                </div>

                <button
                  type="button"
                  disabled={isSimulating || isIngesting}
                  onClick={() => void run24hSimulation()}
                  className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-semibold disabled:opacity-35"
                >
                  <Play className="h-3 w-3" strokeWidth={2.2} />
                  {simStale ? "Re-run 24h" : "Run 24h"}
                </button>

                {isSimulating && simProgress && (
                  <div className="space-y-1.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2">
                    <div className="flex items-center justify-between text-[11px] tabular-nums">
                      <span className="font-medium text-[var(--takt-text)]">
                        Iteration {simProgress.iteration}/{simProgress.total_iterations}
                      </span>
                      <button
                        type="button"
                        onClick={() => void cancelCurrentSimulation()}
                        className="text-rose-300 hover:text-rose-200 font-medium"
                      >
                        Cancel
                      </button>
                    </div>
                    <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.1]">
                      <div
                        className="h-full bg-[var(--takt-chalk)] transition-all duration-150"
                        style={{ width: `${Math.round(simProgress.fraction * 100)}%` }}
                      />
                    </div>
                    <p className="truncate text-[10.5px] text-[var(--takt-text-3)]">
                      {simProgress.message}
                    </p>
                  </div>
                )}
              </div>

              {/* Network Section */}
              <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
                <SectionHeader
                  title={`Network (${transitSnapshot?.lines.length ?? 0})`}
                  right={
                    <div className="flex items-center gap-1">
                      {transitSnapshot && (transitSnapshot.lines.length > 0 || transitSnapshot.depots.length > 0) ? (
                        <ConfirmButton
                          disabled={isImportingOsm || isOptimizing || isSimulating || isIngesting}
                          onConfirm={() => void importOsmTransit()}
                          confirmLabel="Replace?"
                          className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
                          title="Replace active network with existing Tram, Light Rail, and Metro routes from OpenStreetMap (Locked Baseline)"
                        >
                          {isImportingOsm ? "OSM…" : "+ OSM"}
                        </ConfirmButton>
                      ) : (
                        <button
                          type="button"
                          disabled={isImportingOsm || isOptimizing || isSimulating || isIngesting}
                          onClick={() => void importOsmTransit()}
                          className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
                          title="Import existing Tram, Light Rail, and Metro routes from OpenStreetMap as Locked Baseline"
                        >
                          {isImportingOsm ? "OSM…" : "+ OSM"}
                        </button>
                      )}
                      <button
                        type="button"
                        disabled={isImportingOsm || isOptimizing || isSimulating || isIngesting}
                        onClick={() => void importGtfs()}
                        className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
                        title="Import GTFS Static .zip feed"
                      >
                        + GTFS
                      </button>
                      {(transitSnapshot?.lines.length ?? 0) > 0 && (
                        <ConfirmButton
                          onConfirm={() => void clearTransitNetwork()}
                          confirmLabel="Clear all?"
                          title="Clear transit network"
                          className="takt-btn-ghost rounded p-1 hover:text-rose-300"
                        >
                          <Trash2 className="h-3 w-3" strokeWidth={1.6} />
                        </ConfirmButton>
                      )}
                    </div>
                  }
                />

                {gtfsStatusMessage && (
                  <div className="rounded-[5px] border border-white/[0.09] bg-white/[0.04] px-2 py-1 text-[10.5px] text-[var(--takt-text-2)]">
                    {gtfsStatusMessage}
                  </div>
                )}

                {transitSnapshot && transitSnapshot.lines.length > 0 ? (
                  <>
                    {/* Compact collapsible engineering validation status */}
                    <button
                      type="button"
                      aria-expanded={issuesOpen}
                      onClick={() => setIssuesOpen(!issuesOpen)}
                      className="flex w-full items-center justify-between rounded-[5px] border border-white/[0.08] bg-[var(--takt-well)] px-2 py-1 text-[10.5px] transition-colors hover:border-white/[0.16]"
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
                        <span className="text-[var(--takt-text)]">
                          {transitSnapshot.validation.error_count > 0
                            ? `${transitSnapshot.validation.error_count} Errors`
                            : transitSnapshot.validation.warning_count > 0
                              ? `${transitSnapshot.validation.warning_count} Warnings`
                              : "Valid"}
                        </span>
                      </span>
                      <span className="flex items-center gap-1 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                        {transitSnapshot.depots.length} depots
                        {transitSnapshot.validation.issues.length > 0 &&
                          (issuesOpen ? (
                            <ChevronDown className="h-3 w-3" strokeWidth={1.6} />
                          ) : (
                            <ChevronRight className="h-3 w-3" strokeWidth={1.6} />
                          ))}
                      </span>
                    </button>

                    {issuesOpen && transitSnapshot.validation.issues.length > 0 && (
                      <div className="max-h-28 space-y-0.5 overflow-y-auto text-[10.5px]">
                        {transitSnapshot.validation.issues.slice(0, 10).map((iss, idx) => (
                          <div
                            key={idx}
                            className={`truncate rounded-[4px] px-1.5 py-0.5 ${
                              iss.severity === "Error"
                                ? "bg-rose-500/12 text-rose-200"
                                : "bg-amber-500/12 text-amber-200"
                            }`}
                            title={iss.message}
                          >
                            {iss.message}
                          </div>
                        ))}
                        {transitSnapshot.validation.issues.length > 10 && (
                          <div className="px-1.5 py-0.5 text-[10px] text-[var(--takt-text-3)]">
                            +{transitSnapshot.validation.issues.length - 10} more issues
                          </div>
                        )}
                      </div>
                    )}

                    {/* Clean Hairline Line List */}
                    <div className="max-h-56 divide-y divide-white/[0.06] overflow-y-auto rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
                      {transitSnapshot.lines.map((line) => {
                        const isSel = selectedLineId === line.id;
                        const hwMin = Math.round(line.peak_headway_s / 60);
                        const nextHw =
                          hwMin <= 3 ? 300 : hwMin <= 5 ? 420 : hwMin <= 7 ? 600 : 180;
                        return (
                          <div
                            key={line.id}
                            className={`group px-2 py-1.5 transition-colors ${
                              isSel ? "bg-white/[0.08]" : "hover:bg-white/[0.04]"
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
                                <span className="truncate text-[11.5px] font-medium text-[var(--takt-text)]">
                                  {line.name}
                                </span>
                                <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                                  {line.length_km.toFixed(1)}km
                                </span>
                              </button>

                              <button
                                type="button"
                                disabled={line.scheduled_runs > 0}
                                onClick={() => void updateLineHeadway(line.id, nextHw)}
                                className="rounded-[4px] border border-white/[0.08] bg-white/[0.05] px-1 py-0.5 font-mono text-[10px] text-[var(--takt-text-2)] tabular-nums hover:border-white/20 hover:text-[var(--takt-text)]"
                                title={line.scheduled_runs > 0 ? "Imported directional GTFS schedule" : "Click to cycle peak headway (3 / 5 / 7 / 10 min)"}
                              >
                                {line.scheduled_runs > 0 ? `${line.scheduled_runs} runs` : `${hwMin}m`}
                              </button>
                              {line.mode === "Tram" && (
                                <button
                                  type="button"
                                  aria-pressed={line.dedicated_lane}
                                  onClick={() =>
                                    void toggleLineDedicated(line.id, !line.dedicated_lane)
                                  }
                                  className={`rounded-[4px] px-1 py-0.5 text-[9.5px] font-medium ${
                                    line.dedicated_lane
                                      ? "bg-white/[0.14] text-[var(--takt-text)]"
                                      : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
                                  }`}
                                  title="Toggle exclusive right-of-way lane"
                                >
                                  ROW
                                </button>
                              )}
                              <button
                                type="button"
                                aria-label={line.locked ? "Unlock line" : "Lock line for optimizer"}
                                aria-pressed={line.locked}
                                onClick={() => void toggleLineLock(line.id, !line.locked)}
                                className={`rounded p-0.5 transition-colors ${
                                  line.locked
                                    ? "text-amber-300"
                                    : "text-[var(--takt-text-3)] opacity-60 hover:opacity-100 hover:text-[var(--takt-text)]"
                                }`}
                                title={
                                  line.locked
                                    ? "Locked (preserved during optimization)"
                                    : "Lock line to keep during optimization"
                                }
                              >
                                {line.locked ? (
                                  <Lock className="h-3 w-3" strokeWidth={1.7} />
                                ) : (
                                  <Unlock className="h-3 w-3" strokeWidth={1.5} />
                                )}
                              </button>
                              <button
                                type="button"
                                aria-label={`Delete ${line.name}`}
                                onClick={() => void removeTransitLine(line.id)}
                                className="rounded p-0.5 text-[var(--takt-text-3)] opacity-45 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 hover:text-rose-300"
                                title="Delete line"
                              >
                                <Trash2 className="h-3 w-3" strokeWidth={1.6} />
                              </button>
                            </div>

                            <div className="mt-0.5 flex justify-between pl-3.5 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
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
                  <div className="rounded-[5px] border border-dashed border-white/[0.1] px-3 py-3 text-center text-[11px] text-[var(--takt-text-3)]">
                    No lines yet. Pick Metro, Tram, BRT, or Bus above, or import GTFS.
                  </div>
                )}

                {transitSnapshot && transitSnapshot.depots.length > 0 && (
                  <div className="space-y-0.5 pt-0.5">
                    {transitSnapshot.depots.map((d) => (
                      <div
                        key={d.id}
                        className="group flex items-center justify-between rounded-[4px] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--takt-text-2)] hover:bg-white/[0.04] tabular-nums"
                      >
                        <span className="truncate">
                          {d.name} · {d.capacity_vehicles} veh
                        </span>
                        <button
                          type="button"
                          aria-label={`Remove ${d.name}`}
                          onClick={() => void removeDepot(d.id)}
                          className="text-[var(--takt-text-3)] opacity-50 group-hover:opacity-100 group-focus-within:opacity-100 hover:text-rose-300"
                        >
                          <X className="h-3 w-3" strokeWidth={1.6} />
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

        {/* Right Panel: Only shown once a city is loaded — fixed 296px width (zero layout reflow!) */}
        {activeCity && rightPanelOpen ? (
          <aside className="takt-panel pointer-events-auto flex max-h-full w-[296px] flex-col overflow-hidden rounded-[8px]">
            <div className="shrink-0 border-b border-white/[0.07] p-2">
              <SegmentedControl
                ariaLabel="Right inspector mode"
                value={optimizerOpen ? "optimize" : "analytics"}
                onChange={(v) => setOptimizerOpen(v === "optimize")}
                options={[
                  { value: "analytics", label: "Analytics" },
                  { value: "optimize", label: "Optimize" },
                ]}
              />
            </div>

            <div className="flex flex-1 flex-col gap-3 overflow-y-auto p-3">
              {optimizerOpen ? (
                <OptimizerDock embedded />
              ) : (
                <>
                  {/* Empty state before first simulation */}
                  {!simResult && !isochroneResult && !scenarioDiff && !(economicsSummary && economicsSummary.lines.length > 0) && (
                    <div className="rounded-[6px] border border-dashed border-white/[0.1] px-3 py-4 text-center space-y-1">
                      <div className="text-[11.5px] font-medium text-[var(--takt-text)]">
                        No simulation data yet
                      </div>
                      <p className="text-[11px] text-[var(--takt-text-3)]">
                        Click <span className="text-[var(--takt-text-2)]">Run 24h</span> on the left
                        to simulate traffic, or switch to{" "}
                        <span className="text-[var(--takt-text-2)]">Optimize</span>.
                      </p>
                    </div>
                  )}

                  {/* A/B Diff vs Baseline A (top priority when active) */}
                  {scenarioDiff && !simStale && (
                    <div className="space-y-2">
                      <SectionHeader
                        title={`Diff vs ${scenarioDiff.baseline_name}`}
                        right={
                          <div className="flex items-center gap-1">
                            {scenarioDiff.demand_changed && (
                              <span
                                className="rounded-[4px] bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-200"
                                title={scenarioDiff.candidate_name}
                              >
                                Demand Δ
                              </span>
                            )}
                            <button
                              type="button"
                              aria-label="Unpin Baseline A"
                              onClick={() => void clearBaselineA()}
                              className="takt-btn-ghost rounded p-0.5"
                              title="Unpin Baseline A"
                            >
                              <X className="h-3 w-3" strokeWidth={1.6} />
                            </button>
                          </div>
                        }
                      />
                      <div className="grid grid-cols-2 gap-x-3 gap-y-1.5 font-mono text-[11.5px] tabular-nums">
                        <div>
                          <div className="text-[10px] font-sans text-[var(--takt-text-3)]">
                            Matched time · {scenarioDiff.matched_trips.toLocaleString()} trips
                          </div>
                          <div
                            className={
                              scenarioDiff.delta_avg_travel_time_min === null ? "text-amber-300" :
                              scenarioDiff.delta_avg_travel_time_min <= 0 ? "text-emerald-400" : "text-rose-400"
                            }
                          >
                            {scenarioDiff.delta_avg_travel_time_min === null
                              ? (scenarioDiff.model_changed ? "Model changed" : "No match")
                              : `${scenarioDiff.delta_avg_travel_time_min >= 0 ? "+" : ""}${scenarioDiff.delta_avg_travel_time_min.toFixed(1)} min`}
                          </div>
                        </div>
                        <div>
                          <div className="text-[10px] font-sans text-[var(--takt-text-3)]">
                            Transit Share
                          </div>
                          <div
                            className={
                              scenarioDiff.delta_transit_share_pct >= 0
                                ? "text-emerald-400"
                                : "text-rose-400"
                            }
                          >
                            {scenarioDiff.delta_transit_share_pct >= 0 ? "+" : ""}
                            {scenarioDiff.delta_transit_share_pct.toFixed(1)} pp
                          </div>
                        </div>
                        <div>
                          <div className="text-[10px] font-sans text-[var(--takt-text-3)]">
                            Car VKT
                          </div>
                          <div
                            className={
                              scenarioDiff.delta_car_vkt_km <= 0
                                ? "text-emerald-400"
                                : "text-rose-400"
                            }
                          >
                            {scenarioDiff.delta_car_vkt_km >= 0 ? "+" : ""}
                            {Math.round(scenarioDiff.delta_car_vkt_km).toLocaleString()} km
                          </div>
                        </div>
                        <div title="Net discounted transit cost change (negative = farebox surplus)">
                          <div className="text-[10px] font-sans text-[var(--takt-text-3)]">
                            Net Cost (NPV)
                          </div>
                          <div
                            className={
                              scenarioDiff.delta_npv_net_m <= 0
                                ? "text-emerald-400"
                                : "text-[var(--takt-text)]"
                            }
                          >
                            {formatUsdM(scenarioDiff.delta_npv_net_m, 0, true)}
                          </div>
                        </div>
                      </div>
                    </div>
                  )}

                  {/* 24h Equilibrium Metrics (immediately visible!) */}
                  {simResult && (
                    <div
                      className={`space-y-2.5 ${scenarioDiff && !simStale ? "border-t border-white/[0.07] pt-2.5" : ""}`}
                    >
                      <SectionHeader
                        title={simResult.metrics.point_queues ? "24h · Point queues" : "24h · Spillback"}
                        right={
                          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                            1:{simResult.agent_scale} scale
                          </span>
                        }
                      />

                      <div className="text-[11px] tabular-nums text-[var(--takt-text-2)]">
                        {simStale && <div className="text-amber-300">Previous run · inputs changed</div>}
                        <div title="How much longer drivers are on the road than on the fastest routes. Zero in a user equilibrium.">
                          Equilibrium gap {(simResult.metrics.relative_gap * 100).toFixed(1)}%
                        </div>
                        {simResult.required_fleet > 0 && (
                          <div className={simResult.depot_shortfall ? "text-amber-300" : ""}>
                            Peak fleet incl. spares {simResult.required_fleet} · Depot shortfall {simResult.depot_shortfall}
                          </div>
                        )}
                        Completed {(simResult.metrics.total_trips - simResult.metrics.unreachable_trips - simResult.metrics.active_at_midnight - simResult.metrics.deferred_trips).toLocaleString()} / {simResult.metrics.total_trips.toLocaleString()}
                        <div className={simResult.metrics.active_at_midnight + simResult.metrics.deferred_trips + simResult.metrics.unreachable_trips > 0 ? "text-amber-300" : ""}>
                          In progress {simResult.metrics.active_at_midnight.toLocaleString()} · Deferred {simResult.metrics.deferred_trips.toLocaleString()} · Unreachable {simResult.metrics.unreachable_trips.toLocaleString()}
                        </div>
                      </div>
                      <div className="grid grid-cols-2 gap-x-3 gap-y-2 font-mono tabular-nums">
                        <div>
                          <div className="font-sans text-[10.5px] text-[var(--takt-text-3)]">
                            Avg / P90 · completed
                          </div>
                          <div className="text-[13px] font-semibold text-[var(--takt-text)]">
                            {simResult.metrics.avg_travel_time_min.toFixed(1)}
                            <span className="text-[var(--takt-text-3)]"> / </span>
                            <span className="text-[var(--takt-text-2)]">
                              {simResult.metrics.p90_travel_time_min.toFixed(1)}m
                            </span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10.5px] text-[var(--takt-text-3)]">
                            Car / PT / Bike / Walk
                          </div>
                          <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                            {simResult.metrics.car_share_pct.toFixed(0)}
                            <span className="text-[var(--takt-text-3)]">/</span>
                            {simResult.metrics.transit_share_pct.toFixed(0)}
                            <span className="text-[var(--takt-text-3)]">/</span>
                            <span className="text-amber-300/90">
                              {(simResult.metrics.bike_share_pct ?? 0).toFixed(0)}
                            </span>
                            <span className="text-[var(--takt-text-3)]">/</span>
                            <span className="text-[var(--takt-text-2)]">
                              {simResult.metrics.walk_share_pct.toFixed(0)}%
                            </span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10.5px] text-[var(--takt-text-3)]">
                            Avg Car Speed
                          </div>
                          <div className="text-[13px] font-semibold text-[var(--takt-text)]">
                            {simResult.metrics.avg_car_speed_kmh.toFixed(1)}{" "}
                            <span className="text-[10px] font-normal text-[var(--takt-text-3)]">
                              km/h
                            </span>
                          </div>
                        </div>
                        <div>
                          <div className="font-sans text-[10.5px] text-[var(--takt-text-3)]">
                            Delay Index
                          </div>
                          <div
                            className={`text-[13px] font-semibold ${
                              simResult.metrics.congestion_index > 1.5
                                ? "text-rose-400"
                                : "text-[var(--takt-text)]"
                            }`}
                          >
                            +{(simResult.metrics.congestion_index * 100).toFixed(0)}%
                          </div>
                        </div>
                      </div>

                      <div className="grid grid-cols-2 gap-y-1 border-t border-white/[0.06] pt-2 font-mono text-[10.5px] tabular-nums">
                        <span className="font-sans text-[var(--takt-text-2)]">Daily Trips</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {simResult.metrics.total_trips.toLocaleString()}
                        </span>
                        <span className="font-sans text-[var(--takt-text-2)]">Car VKT</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {Math.round(simResult.metrics.total_vkt_km).toLocaleString()} km
                        </span>
                        <span className="font-sans text-[var(--takt-text-2)]">Transit Riders</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {simResult.metrics.transit_trips.toLocaleString()}
                        </span>
                        {simResult.metrics.transit_trips > 0 && (
                          <>
                            <span className="font-sans text-[var(--takt-text-2)]">
                              PT Avg / Transfers
                            </span>
                            <span className="text-right text-[var(--takt-text)]">
                              {simResult.metrics.avg_transit_time_min.toFixed(1)}m ·{" "}
                              {simResult.metrics.avg_transit_transfers.toFixed(2)}
                            </span>
                            <span className="font-sans text-[var(--takt-text-2)]">
                              Peak Crowding
                            </span>
                            <span className="text-right text-[var(--takt-text)]">
                              {(simResult.metrics.peak_crowding_ratio * 100).toFixed(0)}% ·{" "}
                              {simResult.metrics.denied_boardings} denied
                            </span>
                          </>
                        )}
                      </div>

                      <HourlyTrafficChart
                        departures={simResult.metrics.hourly_departures}
                        speeds={simResult.metrics.hourly_avg_speed_kmh}
                        currentHour={currentHour}
                      />

                      {simResult.metrics.line_ridership.length > 0 && (
                        <div className="space-y-1 border-t border-white/[0.06] pt-2">
                          <div className="text-[10.5px] font-medium text-[var(--takt-text-2)]">
                            Line Ridership
                          </div>
                          {simResult.metrics.line_ridership.slice(0, 6).map((lr) => (
                            <div
                              key={lr.line_id}
                              className="flex items-center justify-between font-mono text-[10.5px] tabular-nums"
                            >
                              <span className="truncate text-[var(--takt-text)]">{lr.name}</span>
                              <span className="shrink-0 text-[var(--takt-text-2)]">
                                {lr.daily_boardings.toLocaleString()} ·{" "}
                                <span
                                  className={
                                    lr.peak_load_factor > 1.0
                                      ? "text-rose-400"
                                      : "text-[var(--takt-text)]"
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

                  {/* Isochrone Reachability */}
                  {isochroneResult && (
                    <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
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
                                className="takt-btn-secondary rounded-[4px] px-1.5 py-0.5 font-mono text-[10px]"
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
                              aria-label="Clear reachability isochrone"
                              onClick={clearIsochrone}
                              className="takt-btn-ghost rounded p-0.5"
                            >
                              <X className="h-3 w-3" strokeWidth={1.6} />
                            </button>
                          </div>
                        }
                      />
                      <div className="grid grid-cols-3 divide-x divide-white/[0.07] rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] py-1.5 font-mono tabular-nums">
                        <div className="text-center">
                          <div className="text-[10px] text-[var(--takt-text-3)]">≤15m</div>
                          <div className="text-[12.5px] font-semibold text-emerald-400">
                            {isochroneResult.pct_buildings_15m.toFixed(0)}%
                          </div>
                        </div>
                        <div className="text-center">
                          <div className="text-[10px] text-[var(--takt-text-3)]">≤30m</div>
                          <div className="text-[12.5px] font-semibold text-amber-300">
                            {isochroneResult.pct_buildings_30m.toFixed(0)}%
                          </div>
                        </div>
                        <div className="text-center">
                          <div className="text-[10px] text-[var(--takt-text-3)]">≤45m</div>
                          <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                            {isochroneResult.pct_buildings_45m.toFixed(0)}%
                          </div>
                        </div>
                      </div>
                    </div>
                  )}

                  {/* Financial Economics */}
                  {economicsSummary && economicsSummary.lines.length > 0 && (
                    <div className="space-y-1.5 border-t border-white/[0.07] pt-2.5">
                      <SectionHeader
                        title={`Economics · ${economicsSummary.horizon_years}y`}
                        right={
                          econParams.realistic_budget ? (
                            <span
                              className={`text-[10px] font-medium ${
                                economicsSummary.within_budget
                                  ? "text-emerald-400"
                                  : "text-rose-400"
                              }`}
                            >
                              {economicsSummary.within_budget ? "In Cap" : "Over Cap"}
                            </span>
                          ) : null
                        }
                      />
                      <div className="grid grid-cols-2 gap-y-1 font-mono text-[10.5px] tabular-nums">
                        <span className="font-sans text-[var(--takt-text-2)]">CAPEX</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {formatUsdM(economicsSummary.capex_total_m, 1)}
                        </span>
                        <span className="font-sans text-[var(--takt-text-2)]">Annual OPEX</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {formatUsdM(economicsSummary.annual_opex_m, 1)}/yr
                        </span>
                        {economicsSummary.annual_farebox_m > 0 && (
                          <>
                            <span className="font-sans text-[var(--takt-text-2)]">Farebox</span>
                            <span className="text-right text-emerald-400">
                              -{formatUsdM(economicsSummary.annual_farebox_m, 1)}/yr
                            </span>
                          </>
                        )}
                        <span className="font-sans text-[var(--takt-text-2)]">Net Subsidy</span>
                        <span
                          className={`text-right ${
                            economicsSummary.net_annual_subsidy_m <= 0
                              ? "text-emerald-400"
                              : "text-[var(--takt-text)]"
                          }`}
                        >
                          {formatUsdM(economicsSummary.net_annual_subsidy_m, 1)}/yr
                        </span>
                        <span className="font-sans text-[var(--takt-text-2)]">
                          Net {economicsSummary.horizon_years}y Cost
                        </span>
                        <span
                          className={`text-right font-semibold ${
                            economicsSummary.npv_net_cost_m <= 0
                              ? "text-emerald-400"
                              : "text-[var(--takt-text)]"
                          }`}
                        >
                          {formatUsdM(economicsSummary.npv_net_cost_m, 1)}
                        </span>
                        <span className="font-sans text-[var(--takt-text-2)]">Transit CO₂</span>
                        <span className="text-right">
                          {(economicsSummary.annual_transit_co2_tons / 1000).toFixed(1)} kt/yr
                        </span>
                      </div>
                    </div>
                  )}

                  {/* Collapsible Engine Timings & Graph Metadata */}
                  <div className="border-t border-white/[0.07] pt-2">
                    <button
                      type="button"
                      aria-expanded={timingsOpen}
                      onClick={() => setTimingsOpen(!timingsOpen)}
                      className="flex w-full items-center justify-between text-[11px] text-[var(--takt-text-2)] hover:text-[var(--takt-text)] transition-colors"
                    >
                      <span className="flex items-center gap-1 font-medium">
                        {timingsOpen ? (
                          <ChevronDown className="h-3.5 w-3.5" strokeWidth={1.6} />
                        ) : (
                          <ChevronRight className="h-3.5 w-3.5" strokeWidth={1.6} />
                        )}
                        Telemetry
                      </span>
                      <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                        {(activeCity.stats.num_edges / 1000).toFixed(0)}k edges
                      </span>
                    </button>

                    {timingsOpen && (
                      <div className="mt-1.5 grid grid-cols-2 gap-y-0.5 font-mono text-[10.5px] text-[var(--takt-text-3)] tabular-nums">
                        <span className="font-sans">Nodes / Edges</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {(activeCity.stats.num_nodes / 1000).toFixed(1)}k /{" "}
                          {(activeCity.stats.num_edges / 1000).toFixed(1)}k
                        </span>
                        <span className="font-sans">Elevation</span>
                        <span className="text-right text-[var(--takt-text)]">
                          {activeCity.stats.min_elev_m.toFixed(0)}–
                          {activeCity.stats.max_elev_m.toFixed(0)}m
                        </span>
                        {simResult && (
                          <>
                            <span className="font-sans">Shifted departures</span>
                            <span className="text-right text-[var(--takt-text)]">
                              {simResult.metrics.shifted_departures.toLocaleString()}
                            </span>
                            <span className="font-sans">Queue exchanges</span>
                            <span className="text-right text-[var(--takt-text)]">
                              {simResult.metrics.gridlock_releases.toLocaleString()}
                            </span>
                          </>
                        )}
                        {(simResult ? simResult.timings : activeCity.timings).map((t) => (
                          <div
                            key={t.stage}
                            className="col-span-2 flex justify-between text-[var(--takt-text-3)]"
                          >
                            <span className="font-sans">{t.stage}</span>
                            <span className="text-[var(--takt-text-2)]">
                              {t.duration_ms.toFixed(1)} ms
                            </span>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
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
              <div className="takt-panel pointer-events-auto w-full max-w-[460px] rounded-[8px] p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.07] pb-1.5">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="font-semibold text-[var(--takt-text)] truncate">
                      {selectLinkResult.road_class} Link #{selectLinkResult.edge_id}
                    </span>
                    <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                      {selectLinkResult.compute_ms.toFixed(0)} ms
                    </span>
                  </div>
                  <button
                    type="button"
                    aria-label="Close link inspector"
                    onClick={clearSelectLink}
                    className="takt-btn-ghost rounded p-0.5"
                  >
                    <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono tabular-nums">
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">
                      Completed trips
                    </div>
                    <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                      {selectLinkResult.daily_vehicles.toLocaleString()}
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">
                      Peak Delay
                    </div>
                    <div className="text-[12.5px] font-semibold text-rose-400">
                      {(selectLinkResult.peak_congestion_ratio * 100).toFixed(0)}%
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">OD Flows</div>
                    <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                      {selectLinkResult.top_od_pairs.length} pairs
                    </div>
                  </div>
                </div>
                {selectLinkResult.suggested_corridor_lonlat.length >= 2 && (
                  <div className="mt-2.5 flex items-center justify-end gap-1.5 border-t border-white/[0.07] pt-2">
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
                      className="takt-btn-primary flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold"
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
              <div className="takt-panel pointer-events-auto w-full max-w-[420px] rounded-[8px] p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.07] pb-1.5">
                  <div className="flex items-center gap-2 min-w-0">
                    <span
                      className="h-2 w-2 shrink-0 rounded-full"
                      style={{
                        backgroundColor: MODE_DOT_COLORS[inspectedStop.mode] ?? "#eef0f4",
                      }}
                    />
                    <span className="truncate font-semibold text-[var(--takt-text)]">
                      {inspectedStop.name}
                    </span>
                    <span className="text-[10.5px] text-[var(--takt-text-3)]">
                      {inspectedStop.mode}
                    </span>
                  </div>
                  <button
                    type="button"
                    aria-label="Close station inspector"
                    onClick={() => inspectTransitStop(null)}
                    className="takt-btn-ghost rounded p-0.5"
                  >
                    <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                  </button>
                </div>
                <div className="mt-2 grid grid-cols-3 gap-2 font-mono tabular-nums">
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">Depth</div>
                    <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                      {inspectedStop.depth_m > 0.5
                        ? `-${inspectedStop.depth_m.toFixed(0)}m`
                        : "Street"}
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">Access</div>
                    <div className="text-[12.5px] font-semibold text-[var(--takt-text)]">
                      {Math.round(inspectedStop.vertical_access_s)}s
                    </div>
                  </div>
                  <div>
                    <div className="font-sans text-[10px] text-[var(--takt-text-3)]">Lines</div>
                    <div className="truncate text-[12.5px] font-semibold text-[var(--takt-text)]">
                      {transitSnapshot?.lines
                        .filter((l) => l.stop_ids.includes(inspectedStop.id))
                        .map((l) => l.name)
                        .join(", ") || "—"}
                    </div>
                  </div>
                </div>
                <div className="mt-2.5 flex justify-end border-t border-white/[0.07] pt-2">
                  <button
                    type="button"
                    onClick={() => {
                      const proj = activeCity.meta.proj;
                      const lon = proj.origin.lon + inspectedStop.x / proj.meters_per_deg_lon;
                      const lat = proj.origin.lat + inspectedStop.y / proj.meters_per_deg_lat;
                      void computeIsochroneAt(lon, lat);
                    }}
                    className="takt-btn-primary rounded-[5px] px-2.5 py-1 text-[11px] font-semibold"
                  >
                    15/30/45m Catchment
                  </button>
                </div>
              </div>
            )}

            {inspectedAgent && (
              <div className="takt-panel pointer-events-auto w-full max-w-[460px] rounded-[8px] p-3 text-[11px]">
                <div className="flex items-center justify-between border-b border-white/[0.07] pb-1.5">
                  <div className="flex items-center gap-2 font-mono tabular-nums">
                    <span className="font-semibold text-[var(--takt-text)]">
                      Agent #{inspectedAgent.agent_id}
                    </span>
                    <span className="text-[10.5px] text-[var(--takt-text-2)]">
                      {inspectedAgent.primary_mode} ·{" "}
                      {inspectedAgent.total_daily_travel_min.toFixed(1)} min/day
                    </span>
                  </div>
                  <div className="flex items-center gap-1">
                    <button
                      type="button"
                      aria-pressed={followAgent}
                      onClick={() => setFollowAgent(!followAgent)}
                      className={`flex items-center gap-1 rounded-[5px] px-2 py-0.5 text-[10.5px] font-medium transition-colors ${
                        followAgent
                          ? "border border-white/25 bg-[var(--takt-active)] text-[var(--takt-text)]"
                          : "takt-btn-secondary"
                      }`}
                    >
                      <Navigation className="h-2.5 w-2.5" strokeWidth={1.6} />
                      {followAgent ? "Following" : "Follow"}
                    </button>
                    <button
                      type="button"
                      aria-label="Close agent inspector"
                      onClick={clearInspectedAgent}
                      className="takt-btn-ghost rounded p-0.5"
                    >
                      <X className="h-3.5 w-3.5" strokeWidth={1.6} />
                    </button>
                  </div>
                </div>
                <div className="mt-2 max-h-28 divide-y divide-white/[0.06] overflow-y-auto font-mono text-[10.5px] tabular-nums">
                  {inspectedAgent.legs.map((leg) => {
                    const hh = String(Math.floor(leg.departure_s / 3600)).padStart(2, "0");
                    const mm = String(Math.floor((leg.departure_s % 3600) / 60)).padStart(2, "0");
                    const active = leg.trip_id === inspectedAgent.selected_trip_id;
                    return (
                      <button
                        key={leg.trip_id}
                        type="button"
                        onClick={() => selectAgentLeg(leg.trip_id, leg.departure_s)}
                        className={`flex w-full items-center justify-between px-2 py-1 text-left transition-colors ${
                          active
                            ? "bg-white/[0.09] text-[var(--takt-text)]"
                            : "text-[var(--takt-text-2)] hover:bg-white/[0.045] hover:text-[var(--takt-text)]"
                        }`}
                      >
                        <span>
                          {hh}:{mm} · {leg.purpose}
                        </span>
                        <span>
                          {leg.mode} · {leg.distance_km.toFixed(1)} km ·{" "}
                          <strong className="text-[var(--takt-text)]">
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

        {/* Quiet bottom telemetry strip */}
        <div className="flex items-center justify-between gap-2 pr-12">
          <div className="pointer-events-auto flex h-6 items-center gap-2 rounded-[5px] border border-white/[0.08] bg-[#111215]/92 px-2.5 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
            {hoverInfo ? (
              <>
                <span className="text-[var(--takt-text)]">
                  {hoverInfo.lat.toFixed(4)}, {hoverInfo.lon.toFixed(4)}
                </span>
                <span className="text-white/20">·</span>
                <span>{hoverInfo.elev_m.toFixed(0)} m</span>
                <span className="text-white/20">·</span>
                <span
                  className={
                    hoverInfo.slope_pct > 6 ? "text-rose-400" : "text-[var(--takt-text-2)]"
                  }
                >
                  {hoverInfo.slope_pct.toFixed(1)}%
                </span>
              </>
            ) : (
              <span className="font-sans text-[10.5px] text-[var(--takt-text-3)]">
                {activeCity
                  ? simResult
                    ? "Space play · X x-ray · Click road, station, or vehicle"
                    : "Run 24h to simulate · X x-ray"
                  : "Open a saved city, demo city, or import an area to begin"}
              </span>
            )}
          </div>

          {activeCity && (
            <div className="pointer-events-auto hidden md:flex h-6 items-center gap-2.5 rounded-[5px] border border-white/[0.08] bg-[#111215]/92 px-2.5 text-[10.5px] text-[var(--takt-text-2)]">
              {colorMode === "delta" ? (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" /> Relief
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-zinc-400" /> Flat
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
                  <span className="flex items-center gap-1 font-mono">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" /> &lt;3%
                  </span>
                  <span className="flex items-center gap-1 font-mono">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> 3–7%
                  </span>
                  <span className="flex items-center gap-1 font-mono">
                    <span className="h-1.5 w-1.5 rounded-full bg-rose-400" /> &gt;7%
                  </span>
                </>
              ) : (
                <>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-pink-400" /> Highway
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-amber-400" /> Primary
                  </span>
                  <span className="flex items-center gap-1">
                    <span className="h-1.5 w-1.5 rounded-full bg-sky-400" /> Secondary
                  </span>
                </>
              )}
              {layers.h3Hexes && simResult && (
                <>
                  <span className="text-white/20">·</span>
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
