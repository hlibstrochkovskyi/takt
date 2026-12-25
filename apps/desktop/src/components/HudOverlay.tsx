import { AlertTriangle, X } from "lucide-react";
import { useEffect } from "react";
import type { LoadedCityPayload } from "../ipc/types";
import { useStoreFields } from "../store/appStore";
import { CityCatalog } from "./CitySwitcher";
import { CrossSectionPanel } from "./CrossSectionPanel";
import { InspectorCards } from "./hud/InspectorCards";
import { NetworkPanel } from "./hud/NetworkPanel";
import { ResultsPanel } from "./hud/ResultsPanel";
import { SimulationPanel } from "./hud/SimulationPanel";
import { StatusBar } from "./hud/StatusBar";
import { ToolStrip } from "./hud/ToolStrip";
import { TopBar } from "./hud/TopBar";
import { OptimizerPanel } from "./optimizer/OptimizerPanel";
import { TimelineDock } from "./TimelineDock";
import { SegmentedControl } from "./ui";

/** All panels above the map. */
export function HudOverlay() {
  const { activeCity, leftPanelOpen, rightPanelOpen } = useStoreFields(
    "activeCity",
    "leftPanelOpen",
    "rightPanelOpen",
  );
  const showsRightPanel = activeCity !== null && rightPanelOpen;

  // The zoom buttons of the map stay clear of the right panel.
  useEffect(() => {
    const right = showsRightPanel ? "316px" : "10px";
    document.documentElement.style.setProperty("--takt-map-ctrl-right", right);
  }, [showsRightPanel]);

  return (
    <div className="pointer-events-none fixed inset-0 z-10 flex flex-col justify-between p-2.5">
      <MapTooltip />
      <TopBar />
      <div className="pointer-events-none absolute inset-x-0 top-[56px] z-20 flex flex-col items-center gap-1.5 px-3">
        <Notices />
        <ToolStrip />
      </div>

      <div className="my-2 flex flex-1 items-start justify-between gap-2.5 overflow-hidden">
        {!leftPanelOpen ? (
          <div />
        ) : activeCity ? (
          <aside className="takt-panel pointer-events-auto flex max-h-full w-[268px] flex-col gap-3 overflow-y-auto rounded-[8px] p-3">
            <SimulationPanel city={activeCity} />
            <NetworkPanel />
          </aside>
        ) : (
          <Launcher />
        )}
        {showsRightPanel && <RightPanel city={activeCity} />}
      </div>

      <div className="flex flex-col gap-2">
        <InspectorCards />
        <CrossSectionPanel />
        <TimelineDock />
        <StatusBar />
      </div>
    </div>
  );
}

function Launcher() {
  return (
    <div className="takt-panel pointer-events-auto flex max-h-full w-[308px] flex-col overflow-y-auto rounded-[8px] p-3">
      <div className="mb-2.5 border-b border-white/[0.07] pb-2">
        <div className="text-[12px] font-semibold text-[var(--takt-text)]">Open City</div>
      </div>
      <CityCatalog />
    </div>
  );
}

function RightPanel({ city }: { city: LoadedCityPayload }) {
  const { optimizerOpen, setOptimizerOpen } = useStoreFields("optimizerOpen", "setOptimizerOpen");
  return (
    <aside className="takt-panel pointer-events-auto flex max-h-full w-[296px] flex-col overflow-hidden rounded-[8px]">
      <div className="shrink-0 border-b border-white/[0.07] p-2">
        <SegmentedControl
          ariaLabel="Right inspector mode"
          value={optimizerOpen ? "optimize" : "analytics"}
          onChange={(tab) => setOptimizerOpen(tab === "optimize")}
          options={[
            { value: "analytics", label: "Analytics" },
            { value: "optimize", label: "Optimize" },
          ]}
        />
      </div>
      <div className="flex-1 overflow-y-auto p-3">
        {optimizerOpen ? <OptimizerPanel /> : <ResultsPanel city={city} />}
      </div>
    </aside>
  );
}

/** Describes what is under the pointer. */
function MapTooltip() {
  const { hoveredEntity } = useStoreFields("hoveredEntity");
  if (!hoveredEntity) return null;
  const { title, subtitle, detail, x, y } = hoveredEntity;
  return (
    <div
      className="takt-popover pointer-events-none fixed z-50 max-w-[244px] rounded-[6px] px-2.5 py-1.5 text-[11px]"
      style={{ left: Math.min(x + 14, window.innerWidth - 260), top: Math.max(54, y - 12) }}
    >
      <div className="font-semibold text-[var(--takt-text)]">{title}</div>
      <div className="font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
        {subtitle}
      </div>
      {detail && <div className="mt-0.5 text-[10.5px] text-[var(--takt-text-3)]">{detail}</div>}
    </div>
  );
}

function Notices() {
  const { isBrowserPreview, error, clearError } = useStoreFields(
    "isBrowserPreview",
    "error",
    "clearError",
  );
  return (
    <>
      {isBrowserPreview && (
        <div className="takt-popover pointer-events-auto rounded-[6px] px-3 py-1.5 text-[11px] text-[var(--takt-text-2)]">
          The browser only shows the interface. Run{" "}
          <code className="rounded bg-white/[0.08] px-1 py-0.5 font-mono text-[10.5px] text-[var(--takt-text)]">
            npm run tauri dev
          </code>{" "}
          for the simulation.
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
    </>
  );
}
