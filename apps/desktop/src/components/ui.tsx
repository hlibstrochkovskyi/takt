import type { ReactNode } from "react";

export function formatUsdM(val: number, decimals = 1, showPlus = false): string {
  const abs = Math.abs(val).toFixed(decimals);
  if (val < -1e-6) return `-$${abs}M`;
  if (showPlus && val > 1e-6) return `+$${abs}M`;
  return `$${abs}M`;
}

export function SectionHeader({
  title,
  right,
}: {
  title: string;
  right?: ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-[11px] font-medium tracking-[0.02em] text-[#8b909a]">
        {title}
      </span>
      {right}
    </div>
  );
}

export function PrecisionSlider({
  label,
  valueDisplay,
  value,
  min,
  max,
  step,
  onChange,
  rightExtra,
  compact = false,
}: {
  label: string;
  valueDisplay: ReactNode;
  value: number;
  min: number;
  max: number;
  step: number;
  onChange: (value: number) => void;
  rightExtra?: ReactNode;
  compact?: boolean;
}) {
  const pct = max > min ? Math.max(0, Math.min(100, ((value - min) / (max - min)) * 100)) : 0;
  return (
    <div className={compact ? "space-y-0.5" : "space-y-1"}>
      <div className="flex items-center justify-between gap-2 text-[11px]">
        <span className="text-[#9499a6] truncate">{label}</span>
        <div className="flex items-center gap-1.5 shrink-0">
          {rightExtra}
          <span className="font-mono text-[11px] text-[#eceef2] tabular-nums">
            {valueDisplay}
          </span>
        </div>
      </div>
      <div className="relative flex h-4 items-center">
        <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.1]" />
        <div
          className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[#d4d7de]"
          style={{ width: `${pct}%` }}
        />
        <input
          type="range"
          min={min}
          max={max}
          step={step}
          value={value}
          onChange={(e) => onChange(Number(e.target.value))}
          className="takt-range relative z-10 w-full"
        />
      </div>
    </div>
  );
}

export function ToggleSwitch({
  checked,
  onChange,
  disabled = false,
  label,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className="inline-flex items-center gap-1.5 disabled:opacity-40 cursor-pointer"
    >
      {label && <span className="text-[11px] text-[#9499a6]">{label}</span>}
      <span
        className={`relative inline-flex h-[16px] w-[28px] shrink-0 items-center rounded-full border transition-colors duration-150 ${
          checked
            ? "border-white/30 bg-[#eceef2]"
            : "border-white/10 bg-white/[0.06]"
        }`}
      >
        <span
          className={`h-[11px] w-[11px] rounded-full transition-transform duration-150 ${
            checked
              ? "translate-x-[13px] bg-[#0b0c0e]"
              : "translate-x-[2px] bg-[#7a808d]"
          }`}
        />
      </span>
    </button>
  );
}

export function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
  size = "sm",
}: {
  options: Array<{
    value: T;
    label: string;
    disabled?: boolean;
    title?: string;
    dotColor?: string;
  }>;
  value: T;
  onChange: (value: T) => void;
  size?: "xs" | "sm";
}) {
  return (
    <div
      className="grid gap-0.5 rounded-[7px] border border-white/[0.07] bg-black/35 p-0.5"
      style={{ gridTemplateColumns: `repeat(${options.length}, minmax(0, 1fr))` }}
    >
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            type="button"
            disabled={opt.disabled}
            title={opt.title}
            onClick={() => onChange(opt.value)}
            className={`flex items-center justify-center gap-1 rounded-[5px] font-medium transition-all duration-100 disabled:opacity-30 ${
              size === "xs" ? "py-1 text-[10px]" : "py-1 text-[11px]"
            } ${
              active
                ? "bg-[#252830] text-[#eceef2] shadow-[inset_0_1px_0_rgba(255,255,255,0.08)]"
                : "text-[#7a808d] hover:text-[#c7cbd4]"
            }`}
          >
            {opt.dotColor && (
              <span
                className="h-1.5 w-1.5 rounded-full shrink-0"
                style={{ backgroundColor: opt.dotColor }}
              />
            )}
            <span className="truncate">{opt.label}</span>
          </button>
        );
      })}
    </div>
  );
}

export const MODE_DOT_COLORS: Record<string, string> = {
  Metro: "#a78bfa",
  Tram: "#f43f5e",
  Brt: "#f59e0b",
  Bus: "#38bdf8",
};
