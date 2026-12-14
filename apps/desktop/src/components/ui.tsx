import { type ReactNode, useEffect, useId, useRef, useState } from "react";

export function formatUsdM(val: number, decimals = 1, showPlus = false): string {
  const absVal = Math.abs(val);
  const sign = val < -1e-6 ? "-" : showPlus && val > 1e-6 ? "+" : "";
  if (absVal >= 1000) {
    return `${sign}$${(absVal / 1000).toFixed(2)}B`;
  }
  return `${sign}$${absVal.toFixed(decimals)}M`;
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
      <span className="text-[11px] font-semibold tracking-[0.015em] text-[var(--takt-text)]">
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
  editable = true,
  editUnit,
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
  editable?: boolean;
  editUnit?: string;
}) {
  const id = useId();
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (editing) {
      inputRef.current?.focus();
      inputRef.current?.select();
    }
  }, [editing]);

  const pct = max > min ? Math.max(0, Math.min(100, ((value - min) / (max - min)) * 100)) : 0;

  const commitDraft = () => {
    const cleaned = draft.trim().replace(/[$,%\s,]/g, "");
    const parsed = Number(cleaned);
    if (Number.isFinite(parsed)) {
      const clamped = Math.max(min, Math.min(max, parsed));
      onChange(clamped);
    }
    setEditing(false);
  };

  return (
    <div className={compact ? "space-y-0.5" : "space-y-1"}>
      <div className="flex items-center justify-between gap-2 text-[11px]">
        <label htmlFor={id} className="text-[var(--takt-text-2)] truncate cursor-pointer">
          {label}
        </label>
        <div className="flex items-center gap-1.5 shrink-0">
          {rightExtra}
          {editable && editing ? (
            <div className="flex items-center gap-0.5">
              <input
                ref={inputRef}
                type="text"
                inputMode="decimal"
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onBlur={commitDraft}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitDraft();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setEditing(false);
                  }
                }}
                aria-label={`${label} numeric value`}
                className="w-16 rounded-[4px] border border-white/25 bg-[var(--takt-well)] px-1 py-0 text-right font-mono text-[11px] text-[var(--takt-text)] tabular-nums focus:outline-none"
              />
              {editUnit && (
                <span className="font-mono text-[10px] text-[var(--takt-text-3)]">{editUnit}</span>
              )}
            </div>
          ) : editable ? (
            <button
              type="button"
              onClick={() => {
                setDraft(String(value));
                setEditing(true);
              }}
              title="Click to enter exact value"
              className="rounded-[4px] px-1 -mr-1 font-mono text-[11px] text-[var(--takt-text)] tabular-nums transition-colors hover:bg-white/[0.08]"
            >
              {valueDisplay}
            </button>
          ) : (
            <span className="font-mono text-[11px] text-[var(--takt-text)] tabular-nums">
              {valueDisplay}
            </span>
          )}
        </div>
      </div>
      <div className="relative flex h-4 items-center">
        <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.12]" />
        <div
          className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[#d4d8e2]"
          style={{ width: `${pct}%` }}
        />
        <input
          id={id}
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
  ariaLabel,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label?: string;
  ariaLabel?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel ?? label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className="inline-flex items-center gap-1.5 rounded-[4px] disabled:opacity-40 cursor-pointer"
    >
      {label && <span className="text-[11px] text-[var(--takt-text-2)]">{label}</span>}
      <span
        className={`relative inline-flex h-[16px] w-[28px] shrink-0 items-center rounded-full border transition-colors duration-150 ${
          checked
            ? "border-white/30 bg-[var(--takt-chalk)]"
            : "border-white/15 bg-white/[0.07]"
        }`}
      >
        <span
          className={`h-[11px] w-[11px] rounded-full transition-transform duration-150 ${
            checked
              ? "translate-x-[13px] bg-[var(--takt-ink)]"
              : "translate-x-[2px] bg-[var(--takt-text-3)]"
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
  ariaLabel,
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
  ariaLabel?: string;
}) {
  return (
    <div
      role="group"
      aria-label={ariaLabel}
      className="grid gap-0.5 rounded-[7px] border border-white/[0.08] bg-[var(--takt-well)] p-0.5"
      style={{ gridTemplateColumns: `repeat(${options.length}, minmax(0, 1fr))` }}
    >
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            type="button"
            aria-pressed={active}
            disabled={opt.disabled}
            title={opt.title}
            onClick={() => onChange(opt.value)}
            className={`flex items-center justify-center gap-1 rounded-[5px] font-medium transition-colors duration-100 disabled:opacity-35 ${
              size === "xs" ? "py-1 text-[10px]" : "py-1 text-[11px]"
            } ${
              active
                ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
                : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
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

/** Two-step inline confirmation button — prevents accidental destructive wipes without a modal. */
export function ConfirmButton({
  onConfirm,
  children,
  confirmLabel = "Confirm?",
  className = "",
  confirmClassName = "",
  title,
  disabled = false,
}: {
  onConfirm: () => void;
  children: ReactNode;
  confirmLabel?: string;
  className?: string;
  confirmClassName?: string;
  title?: string;
  disabled?: boolean;
}) {
  const [armed, setArmed] = useState(false);

  useEffect(() => {
    if (!armed) return;
    const t = window.setTimeout(() => setArmed(false), 3000);
    return () => window.clearTimeout(t);
  }, [armed]);

  return (
    <button
      type="button"
      disabled={disabled}
      title={armed ? "Click again to confirm" : title}
      onClick={(e) => {
        e.stopPropagation();
        if (armed) {
          setArmed(false);
          onConfirm();
        } else {
          setArmed(true);
        }
      }}
      className={
        armed
          ? confirmClassName ||
            "rounded-[5px] border border-rose-500/40 bg-rose-500/15 px-1.5 py-0.5 text-[10px] font-medium text-rose-200 transition-colors hover:bg-rose-500/25"
          : className
      }
    >
      {armed ? confirmLabel : children}
    </button>
  );
}

export const MODE_DOT_COLORS: Record<string, string> = {
  Metro: "#a78bfa",
  Tram: "#f43f5e",
  Brt: "#f59e0b",
  Bus: "#38bdf8",
};
