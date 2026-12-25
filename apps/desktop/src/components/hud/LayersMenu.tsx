import { Eye, EyeOff, Layers } from "lucide-react";
import { useRef } from "react";
import { useStoreFields } from "../../store/appStore";
import type { LayerVisibility } from "../../store/view";
import { PRESSED, SectionHeader, SegmentedControl, useDismiss } from "../ui";

const ROWS: [keyof LayerVisibility, string][] = [
  ["roads", "Roads"],
  ["transit", "Transit"],
  ["buildings3d", "Buildings 3D"],
  ["agents", "Vehicles"],
  ["isochrone", "Isochrone"],
  ["desireLines", "Desire Arcs"],
  ["h3Hexes", "H3 Demand"],
  ["gateways", "Gateways"],
  ["water", "Water"],
];

export function LayersMenu({ open, setOpen }: { open: boolean; setOpen: (open: boolean) => void }) {
  const wrap = useRef<HTMLDivElement | null>(null);
  const trigger = useRef<HTMLButtonElement | null>(null);
  useDismiss(open, () => setOpen(false), wrap, trigger);

  return (
    <div ref={wrap} className="relative">
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen(!open)}
        className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-medium transition-colors ${
          open ? PRESSED : "takt-btn-ghost text-[var(--takt-text-2)]"
        }`}
        title="Map layers and road overlay mode"
      >
        <Layers className="h-3.5 w-3.5" strokeWidth={1.6} />
        <span className="hidden lg:inline">Layers</span>
      </button>
      {open && <LayersPopover />}
    </div>
  );
}

function LayersPopover() {
  const s = useStoreFields(
    "layers",
    "colorMode",
    "h3Metric",
    "simResult",
    "baselineEdgeLoads",
    "toggleLayer",
    "setColorMode",
    "setH3Metric",
  );
  const visible = ROWS.filter(([key]) => s.layers[key]).length;
  return (
    <div
      role="dialog"
      aria-label="Map layers"
      className="takt-popover absolute right-0 top-[calc(100%+8px)] z-50 w-[264px] space-y-2.5 rounded-[8px] p-3"
    >
      <SectionHeader
        title="Map Layers"
        right={
          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
            {visible}/{ROWS.length}
          </span>
        }
      />
      <SegmentedControl
        size="xs"
        ariaLabel="Road color overlay"
        value={s.colorMode}
        onChange={s.setColorMode}
        options={[
          { value: "roadClass", label: "Roads" },
          { value: "grade", label: "Grade" },
          { value: "congestion", label: "Traffic", disabled: !s.simResult },
          {
            value: "delta",
            label: "Δ A/B",
            disabled: !s.simResult || !s.baselineEdgeLoads,
            title: s.baselineEdgeLoads ? undefined : "Pin Baseline A first to inspect Δ A/B",
          },
        ]}
      />
      <div className="grid grid-cols-2 gap-x-2 gap-y-0.5">
        {ROWS.map(([key, label]) => (
          <LayerButton
            key={key}
            label={label}
            on={s.layers[key]}
            onClick={() => s.toggleLayer(key)}
          />
        ))}
      </div>
      {s.layers.h3Hexes && s.simResult && (
        <div className="border-t border-white/[0.07] pt-2">
          <SegmentedControl
            size="xs"
            ariaLabel="H3 demand tower metric"
            value={s.h3Metric}
            onChange={s.setH3Metric}
            options={[
              { value: "balance", label: "H/J Split" },
              { value: "residents", label: "Housing" },
              { value: "jobs", label: "Jobs" },
            ]}
          />
        </div>
      )}
    </div>
  );
}

function LayerButton({ label, on, onClick }: { label: string; on: boolean; onClick: () => void }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={onClick}
      className={`flex items-center justify-between rounded-[4px] px-1.5 py-1 text-[11px] transition-colors hover:bg-white/[0.06] ${
        on ? "text-[var(--takt-text)]" : "text-[var(--takt-text-3)]"
      }`}
    >
      <span className="truncate">{label}</span>
      {on ? (
        <Eye className="h-3 w-3 shrink-0 text-[var(--takt-text-2)]" strokeWidth={1.6} />
      ) : (
        <EyeOff className="h-3 w-3 shrink-0 text-[var(--takt-text-disabled)]" strokeWidth={1.5} />
      )}
    </button>
  );
}
