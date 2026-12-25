import { Undo2, X } from "lucide-react";
import type { DemandBrushKind, IsochroneMode, TransitMode } from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { MODE_COLORS, MODE_LABELS, SegmentedControl, ToggleSwitch } from "../ui";

const MODES: TransitMode[] = ["Metro", "Tram", "Brt", "Bus"];

const BRUSH_KINDS: { value: DemandBrushKind; label: string; dotColor: string }[] = [
  { value: "residents", label: "+Housing", dotColor: "#f59e0b" },
  { value: "jobs", label: "+Jobs", dotColor: "#22d3ee" },
  { value: "mixed", label: "+Mixed", dotColor: "#a78bfa" },
];

const REACH_MODES: { value: IsochroneMode; label: string }[] = [
  { value: "Transit", label: "Transit" },
  { value: "Car", label: "Car" },
];

const SEPARATOR = <span className="h-3.5 w-[1px] bg-white/[0.09]" />;

/** Settings of the editing tool in use. */
export function ToolStrip() {
  const { activeCity, editorTool } = useStoreFields("activeCity", "editorTool");
  if (!activeCity || editorTool === "inspect") return null;
  return (
    <div className="takt-popover pointer-events-auto flex h-9 items-center gap-2.5 rounded-[7px] px-3 text-[11px]">
      {editorTool === "place_depot" ? (
        <DepotTool />
      ) : editorTool === "brush_demand" ? (
        <BrushTool />
      ) : editorTool === "isochrone" ? (
        <ReachTool />
      ) : (
        <DrawTool />
      )}
    </div>
  );
}

function ExitButton({ label, onExit }: { label: string; onExit?: () => void }) {
  const { setEditorTool } = useStoreFields("setEditorTool");
  return (
    <button
      type="button"
      aria-label={label}
      onClick={() => {
        onExit?.();
        setEditorTool("inspect");
      }}
      className="takt-btn-ghost rounded p-1"
      title={`${label} (Esc)`}
    >
      <X className="h-3.5 w-3.5" strokeWidth={1.6} />
    </button>
  );
}

function DrawTool() {
  const s = useStoreFields(
    "editorTool",
    "draftWaypoints",
    "draftDedicatedLane",
    "draftTspEnabled",
    "draftLocked",
    "setDraftDedicatedLane",
    "setDraftTspEnabled",
    "setDraftLocked",
    "undoDraftWaypoint",
    "clearDraftWaypoints",
    "commitDraftLine",
  );
  const placed = s.draftWaypoints.length;
  const isBrt = s.editorTool === "draw_brt";
  return (
    <>
      <span className="text-[var(--takt-text)] font-medium tabular-nums">
        Place ≥2 stops · {placed} placed
      </span>
      {(isBrt || s.editorTool === "draw_tram") && (
        <>
          {SEPARATOR}
          <ToggleSwitch
            checked={isBrt || s.draftDedicatedLane}
            disabled={isBrt}
            onChange={s.setDraftDedicatedLane}
            label="Exclusive"
          />
          <ToggleSwitch
            checked={s.draftTspEnabled}
            onChange={s.setDraftTspEnabled}
            label="Signal Priority"
          />
        </>
      )}
      {SEPARATOR}
      <span title="Keep this line locked when running the optimizer">
        <ToggleSwitch checked={s.draftLocked} onChange={s.setDraftLocked} label="Lock" />
      </span>
      <button
        type="button"
        aria-label="Undo last stop"
        disabled={placed === 0}
        onClick={s.undoDraftWaypoint}
        className="takt-btn-secondary flex h-6 w-6 items-center justify-center rounded-[5px] disabled:opacity-35"
        title="Undo stop (Backspace)"
      >
        <Undo2 className="h-3 w-3" strokeWidth={1.6} />
      </button>
      <button
        type="button"
        disabled={placed < 2}
        onClick={() => void s.commitDraftLine()}
        className="takt-btn-primary h-6 rounded-[5px] px-2.5 text-[11px] font-semibold disabled:opacity-35"
      >
        Build
      </button>
      <ExitButton label="Cancel drawing" onExit={s.clearDraftWaypoints} />
    </>
  );
}

function DepotTool() {
  const { depotMode, setDepotMode } = useStoreFields("depotMode", "setDepotMode");
  return (
    <>
      <span className="text-[var(--takt-text-2)]">Place depot:</span>
      <div className="w-52">
        <SegmentedControl
          size="xs"
          ariaLabel="Depot transit mode"
          value={depotMode}
          onChange={setDepotMode}
          options={MODES.map((mode) => ({
            value: mode,
            label: MODE_LABELS[mode],
            dotColor: MODE_COLORS[mode],
          }))}
        />
      </div>
      <ExitButton label="Exit depot tool" />
    </>
  );
}

function BrushTool() {
  const s = useStoreFields(
    "demandBrushes",
    "demandBrushKind",
    "demandBrushRadiusM",
    "demandBrushIntensity",
    "setDemandBrushKind",
    "setDemandBrushRadiusM",
    "setDemandBrushIntensity",
    "clearAllDemandBrushes",
  );
  return (
    <>
      <div className="w-44">
        <SegmentedControl
          size="xs"
          ariaLabel="Demand brush type"
          value={s.demandBrushKind}
          onChange={s.setDemandBrushKind}
          options={BRUSH_KINDS}
        />
      </div>
      <SmallSlider
        label="Brush radius meters"
        display={`${s.demandBrushRadiusM}m`}
        value={s.demandBrushRadiusM}
        range={[200, 1200, 50]}
        onChange={s.setDemandBrushRadiusM}
      />
      <SmallSlider
        label="Brush intensity multiplier"
        display={`${s.demandBrushIntensity.toFixed(1)}×`}
        value={s.demandBrushIntensity}
        range={[1, 5, 0.5]}
        onChange={s.setDemandBrushIntensity}
      />
      {s.demandBrushes.length > 0 && (
        <button
          type="button"
          onClick={() => void s.clearAllDemandBrushes()}
          className="takt-btn-secondary h-6 rounded-[5px] px-2 text-[10.5px] text-rose-300"
        >
          Clear ({s.demandBrushes.length})
        </button>
      )}
      <ExitButton label="Exit brush tool" />
    </>
  );
}

function SmallSlider({
  label,
  display,
  value,
  range: [min, max, step],
  onChange,
}: {
  label: string;
  display: string;
  value: number;
  range: [number, number, number];
  onChange: (value: number) => void;
}) {
  return (
    <div className="flex items-center gap-1.5 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums">
      <span>{display}</span>
      <input
        type="range"
        aria-label={label}
        min={min}
        max={max}
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="takt-range takt-range-rail w-16"
      />
    </div>
  );
}

function ReachTool() {
  const { isochroneMode, setIsochroneMode } = useStoreFields("isochroneMode", "setIsochroneMode");
  return (
    <>
      <span className="text-[var(--takt-text-2)]">Click map for 15/30/45m reachability:</span>
      <div className="w-28">
        <SegmentedControl
          size="xs"
          ariaLabel="Reachability transport mode"
          value={isochroneMode}
          onChange={(mode) => void setIsochroneMode(mode)}
          options={REACH_MODES}
        />
      </div>
      <ExitButton label="Exit reachability tool" />
    </>
  );
}
