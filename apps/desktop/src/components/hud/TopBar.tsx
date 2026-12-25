import { ArrowDownToLine, Download, PanelLeft, PanelRight, Pin, X } from "lucide-react";
import { useEffect, useState } from "react";
import type { EditorTool } from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { CitySwitcher } from "../CitySwitcher";
import { PlaceSearch } from "../PlaceSearch";
import { Dot, MODE_COLORS, PRESSED } from "../ui";
import { LayersMenu } from "./LayersMenu";

type Menu = "city" | "search" | "layers";

const TOOLS: { tool: EditorTool; label: string; color?: string }[] = [
  { tool: "inspect", label: "Select" },
  { tool: "draw_metro", label: "Metro", color: MODE_COLORS.Metro },
  { tool: "draw_tram", label: "Tram", color: MODE_COLORS.Tram },
  { tool: "draw_brt", label: "BRT", color: MODE_COLORS.Brt },
  { tool: "draw_bus", label: "Bus", color: MODE_COLORS.Bus },
  { tool: "place_depot", label: "Depot" },
  { tool: "brush_demand", label: "Brush" },
  { tool: "isochrone", label: "Reach" },
];

const ACTION =
  "takt-btn-ghost flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium disabled:opacity-35";
const SEPARATOR = <span className="h-3.5 w-[1px] bg-white/[0.09]" />;

export function TopBar() {
  const s = useStoreFields(
    "activeCity",
    "selectionMode",
    "leftPanelOpen",
    "rightPanelOpen",
    "setSelectionMode",
    "setLeftPanelOpen",
    "setRightPanelOpen",
  );
  const [menu, setMenu] = useState<Menu | null>(null);
  const propsOf = (name: Menu) => ({
    open: menu === name,
    setOpen: (open: boolean) => setMenu(open ? name : null),
  });

  useEffect(() => {
    if (s.selectionMode) setMenu(null);
  }, [s.selectionMode]);

  // The header lies above the panels, so that its menus are not covered by them.
  return (
    <header className="takt-panel relative z-30 pointer-events-auto flex h-10 shrink-0 items-center justify-between gap-1.5 rounded-[8px] px-2">
      <div className="flex items-center gap-1 min-w-0">
        <PanelButton side="left" open={s.leftPanelOpen} setOpen={s.setLeftPanelOpen} />
        <span className="px-1 text-[11px] font-semibold tracking-[0.16em] text-[var(--takt-text)] uppercase select-none">
          Takt
        </span>
        {SEPARATOR}
        <CitySwitcher
          {...propsOf("city")}
          leftPanelOpen={s.leftPanelOpen}
          onOpenLauncher={() => s.setLeftPanelOpen(true)}
        />
        <PlaceSearch {...propsOf("search")} />
      </div>

      {s.activeCity && <ToolButtons />}

      <div className="flex items-center gap-1 shrink-0">
        {s.selectionMode && (
          <button
            type="button"
            onClick={() => s.setSelectionMode(false)}
            className="takt-btn-primary flex h-7 items-center gap-1 rounded-[6px] px-2 text-[11px] font-semibold"
            title="Cancel area selection (Esc)"
          >
            Selecting…
            <X className="h-3 w-3" strokeWidth={1.8} />
          </button>
        )}
        {s.activeCity && (
          <>
            <LayersMenu {...propsOf("layers")} />
            <ViewButtons />
            <BaselineButton />
            <ExportButton />
            {SEPARATOR}
            <PanelButton side="right" open={s.rightPanelOpen} setOpen={s.setRightPanelOpen} />
          </>
        )}
      </div>
    </header>
  );
}

function PanelButton({
  side,
  open,
  setOpen,
}: {
  side: "left" | "right";
  open: boolean;
  setOpen: (open: boolean) => void;
}) {
  const Icon = side === "left" ? PanelLeft : PanelRight;
  const label = `${open ? "Hide" : "Show"} ${side} inspector`;
  return (
    <button
      type="button"
      aria-label={label}
      aria-pressed={open}
      onClick={() => setOpen(!open)}
      className={`takt-btn-ghost flex h-7 w-7 items-center justify-center rounded-[6px] ${
        open ? "text-[var(--takt-text)]" : "text-[var(--takt-text-3)]"
      }`}
      title={label}
    >
      <Icon className="h-3.5 w-3.5" strokeWidth={1.6} />
    </button>
  );
}

function ToolButtons() {
  const { editorTool, setEditorTool } = useStoreFields("editorTool", "setEditorTool");
  return (
    <div
      role="toolbar"
      aria-label="Map editing tools"
      className="flex items-center gap-0.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-0.5"
    >
      {TOOLS.map(({ tool, label, color }) => (
        <button
          key={tool}
          type="button"
          aria-pressed={editorTool === tool}
          onClick={() => setEditorTool(tool)}
          className={`flex h-6 items-center gap-1 rounded-[5px] px-1.5 xl:px-2 text-[11px] font-medium whitespace-nowrap transition-colors duration-100 ${
            editorTool === tool
              ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
              : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
          }`}
        >
          {color && <Dot color={color} />}
          {label}
        </button>
      ))}
    </div>
  );
}

function ViewButtons() {
  const { layers, h3Metric, simResult, simStale, toggleLayer, toggleDemandView } = useStoreFields(
    "layers",
    "h3Metric",
    "simResult",
    "simStale",
    "toggleLayer",
    "toggleDemandView",
  );
  const showsDemand = layers.h3Hexes && layers.desireLines && h3Metric === "balance";
  const look = (on: boolean) =>
    `flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors disabled:opacity-35 ${
      on ? PRESSED : "takt-btn-ghost text-[var(--takt-text-2)]"
    }`;
  return (
    <>
      <button
        type="button"
        aria-pressed={layers.xray}
        onClick={() => toggleLayer("xray")}
        className={look(layers.xray)}
        title="Fade the surface to show tunnels (X)"
      >
        <ArrowDownToLine className="h-3.5 w-3.5" strokeWidth={1.6} />
        <span className="hidden lg:inline">X-Ray</span>
      </button>
      <button
        type="button"
        aria-pressed={showsDemand}
        disabled={!simResult || simStale}
        onClick={toggleDemandView}
        className={look(showsDemand)}
        title="Show homes and jobs as towers and the busiest connections as arcs"
      >
        Demand
      </button>
    </>
  );
}

function BaselineButton() {
  const s = useStoreFields(
    "pinnedBaselineName",
    "baselineEdgeLoads",
    "simResult",
    "simStale",
    "colorMode",
    "setColorMode",
    "setRightPanelOpen",
    "setOptimizerOpen",
    "pinCurrentAsBaselineA",
    "clearBaselineA",
  );
  if (!s.pinnedBaselineName) {
    return (
      <button
        type="button"
        disabled={!s.simResult || s.simStale}
        onClick={() => void s.pinCurrentAsBaselineA()}
        className={ACTION}
        title="Pin current 24h simulation as Baseline A"
      >
        <Pin className="h-3 w-3" strokeWidth={1.6} />
        <span className="hidden xl:inline">Pin A</span>
      </button>
    );
  }

  const showChange = () => {
    s.setRightPanelOpen(true);
    s.setOptimizerOpen(false);
    if (s.baselineEdgeLoads && s.simResult) {
      s.setColorMode(s.colorMode === "delta" ? "congestion" : "delta");
    }
  };
  const unpin = `Unpin ${s.pinnedBaselineName}`;
  return (
    <div className="flex h-7 items-center rounded-[6px] border border-white/[0.16] bg-white/[0.06] text-[var(--takt-text)]">
      <button
        type="button"
        onClick={showChange}
        className="flex h-full items-center gap-1.5 px-2 text-[11px] font-medium hover:text-white"
        title={`Pinned "${s.pinnedBaselineName}" · Click to toggle Δ A/B road view`}
      >
        <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />
        A/B
      </button>
      <button
        type="button"
        aria-label={unpin}
        onClick={() => void s.clearBaselineA()}
        className="flex h-full items-center border-l border-white/[0.09] px-1.5 text-[var(--takt-text-3)] hover:text-white"
        title={unpin}
      >
        <X className="h-3 w-3" strokeWidth={1.6} />
      </button>
    </div>
  );
}

function ExportButton() {
  const { simResult, simStale, exportCaseStudyReport } = useStoreFields(
    "simResult",
    "simStale",
    "exportCaseStudyReport",
  );
  return (
    <button
      type="button"
      aria-label="Export HTML report"
      disabled={!simResult || simStale}
      onClick={() => void exportCaseStudyReport()}
      className={ACTION}
      title="Export HTML report"
    >
      <Download className="h-3.5 w-3.5" strokeWidth={1.6} />
      <span className="hidden xl:inline">Export</span>
    </button>
  );
}
