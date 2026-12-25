import { ChevronDown, ChevronRight, X } from "lucide-react";
import { type ReactNode, type RefObject, useEffect, useId, useRef, useState } from "react";
import type { TransitMode } from "../ipc/types";

export const MODE_COLORS: Record<TransitMode, string> = {
  Metro: "#a78bfa",
  Tram: "#f43f5e",
  Brt: "#f59e0b",
  Bus: "#38bdf8",
};

export const MODE_LABELS: Record<TransitMode, string> = {
  Metro: "Metro",
  Tram: "Tram",
  Brt: "BRT",
  Bus: "Bus",
};

/** Look of a button in the top bar that is switched on. */
export const PRESSED = "border border-white/25 bg-[var(--takt-active)] text-[var(--takt-text)]";

/** Closes a popover on Escape and on a click outside of it. */
export function useDismiss(
  open: boolean,
  close: () => void,
  popover: RefObject<HTMLElement | null>,
  trigger?: RefObject<HTMLElement | null>,
) {
  const latestClose = useRef(close);
  latestClose.current = close;
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!popover.current?.contains(e.target as Node)) latestClose.current();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      latestClose.current();
      trigger?.current?.focus();
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [open, popover, trigger]);
}

export function Dot({ color, className = "h-1.5 w-1.5" }: { color: string; className?: string }) {
  return (
    <span
      className={`${className} shrink-0 rounded-full`}
      style={{ backgroundColor: color }}
    />
  );
}

export function SectionHeader({ title, right }: { title: string; right?: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-[11px] font-semibold tracking-[0.015em] text-[var(--takt-text)]">
        {title}
      </span>
      {right}
    </div>
  );
}

/** Header of a section that can be folded. */
export function FoldButton({
  open,
  onToggle,
  title,
  right,
}: {
  open: boolean;
  onToggle: () => void;
  title: string;
  right: ReactNode;
}) {
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <button
      type="button"
      aria-expanded={open}
      onClick={onToggle}
      className="flex w-full items-center justify-between text-[11px] text-[var(--takt-text-2)] hover:text-[var(--takt-text)] transition-colors"
    >
      <span className="flex items-center gap-1 font-medium">
        <Chevron className="h-3.5 w-3.5" strokeWidth={1.6} />
        {title}
      </span>
      <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">{right}</span>
    </button>
  );
}

export function CloseButton({
  label,
  onClick,
  title,
  small = false,
}: {
  label: string;
  onClick: () => void;
  title?: string;
  small?: boolean;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      onClick={onClick}
      className="takt-btn-ghost rounded p-0.5"
      title={title}
    >
      <X className={small ? "h-3 w-3" : "h-3.5 w-3.5"} strokeWidth={1.6} />
    </button>
  );
}

/** A number with its name above it. */
export function Metric({
  label,
  children,
  tone = "text-[var(--takt-text)]",
  title,
}: {
  label: string;
  children: ReactNode;
  tone?: string;
  title?: string;
}) {
  return (
    <div title={title}>
      <div className="font-sans text-[10px] text-[var(--takt-text-3)]">{label}</div>
      <div className={`truncate text-[12.5px] font-semibold ${tone}`}>{children}</div>
    </div>
  );
}

/** A row of a table with two columns. */
export function Row({
  label,
  children,
  tone = "text-[var(--takt-text)]",
}: {
  label: string;
  children: ReactNode;
  tone?: string;
}) {
  return (
    <>
      <span className="font-sans text-[var(--takt-text-2)]">{label}</span>
      <span className={`text-right ${tone}`}>{children}</span>
    </>
  );
}

/** Progress of a long computation, with a button to cancel it. */
export function ProgressBox({
  title,
  progress,
  onCancel,
}: {
  title: string;
  progress: { fraction: number; message: string };
  onCancel: () => void;
}) {
  return (
    <div className="space-y-1.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2">
      <div className="flex items-center justify-between text-[11px] tabular-nums">
        <span className="font-medium text-[var(--takt-text)]">{title}</span>
        <button
          type="button"
          onClick={onCancel}
          className="text-rose-300 hover:text-rose-200 font-medium"
        >
          Cancel
        </button>
      </div>
      <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.1]">
        <div
          className="h-full bg-[var(--takt-chalk)] transition-all duration-150"
          style={{ width: `${Math.round(progress.fraction * 100)}%` }}
        />
      </div>
      <p className="truncate text-[10.5px] text-[var(--takt-text-3)]">{progress.message}</p>
    </div>
  );
}

/** Shows a value that turns into a text field when the user clicks on it. */
function EditableValue({
  label,
  value,
  display,
  unit,
  onCommit,
}: {
  label: string;
  value: number;
  display: ReactNode;
  unit?: string;
  onCommit: (value: number) => void;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const editing = draft !== null;

  useEffect(() => {
    if (editing) {
      inputRef.current?.focus();
      inputRef.current?.select();
    }
  }, [editing]);

  if (!editing) {
    return (
      <button
        type="button"
        onClick={() => setDraft(String(value))}
        title="Click to enter exact value"
        className="rounded-[4px] px-1 -mr-1 font-mono text-[11px] text-[var(--takt-text)] tabular-nums transition-colors hover:bg-white/[0.08]"
      >
        {display}
      </button>
    );
  }

  const commit = () => {
    const text = draft.replace(/[$%\s,]/g, "");
    const parsed = Number(text);
    if (text !== "" && Number.isFinite(parsed)) onCommit(parsed);
    setDraft(null);
  };
  return (
    <div className="flex items-center gap-0.5">
      <input
        ref={inputRef}
        type="text"
        inputMode="decimal"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key !== "Enter" && e.key !== "Escape") return;
          e.preventDefault();
          if (e.key === "Enter") commit();
          else setDraft(null);
        }}
        aria-label={`${label} numeric value`}
        className="w-16 rounded-[4px] border border-white/25 bg-[var(--takt-well)] px-1 py-0 text-right font-mono text-[11px] text-[var(--takt-text)] tabular-nums focus:outline-none"
      />
      {unit && <span className="font-mono text-[10px] text-[var(--takt-text-3)]">{unit}</span>}
    </div>
  );
}

/** A slider whose value can also be typed. */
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
  editUnit?: string;
}) {
  const id = useId();
  const clamp = (v: number) => Math.max(min, Math.min(max, v));
  const percent = ((clamp(value) - min) / (max - min)) * 100;

  return (
    <div className={compact ? "space-y-0.5" : "space-y-1"}>
      <div className="flex items-center justify-between gap-2 text-[11px]">
        <label htmlFor={id} className="text-[var(--takt-text-2)] truncate cursor-pointer">
          {label}
        </label>
        <div className="flex items-center gap-1.5 shrink-0">
          {rightExtra}
          <EditableValue
            label={label}
            value={value}
            display={valueDisplay}
            unit={editUnit}
            onCommit={(v) => onChange(clamp(v))}
          />
        </div>
      </div>
      <div className="relative flex h-4 items-center">
        <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.12]" />
        <div
          className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[#d4d8e2]"
          style={{ width: `${percent}%` }}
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
          checked ? "border-white/30 bg-[var(--takt-chalk)]" : "border-white/15 bg-white/[0.07]"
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
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={option.value === value}
          disabled={option.disabled}
          title={option.title}
          onClick={() => onChange(option.value)}
          className={`flex items-center justify-center gap-1 rounded-[5px] py-1 font-medium transition-colors duration-100 disabled:opacity-35 ${
            size === "xs" ? "text-[10px]" : "text-[11px]"
          } ${
            option.value === value
              ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
              : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
          }`}
        >
          {option.dotColor && <Dot color={option.dotColor} />}
          <span className="truncate">{option.label}</span>
        </button>
      ))}
    </div>
  );
}

const CONFIRM_MS = 3000;

/** A button that has to be clicked twice, unless there is nothing to lose. */
export function ConfirmButton({
  onConfirm,
  children,
  confirmLabel,
  className,
  title,
  disabled = false,
  ask = true,
}: {
  onConfirm: () => void;
  children: ReactNode;
  confirmLabel: string;
  className: string;
  title: string;
  disabled?: boolean;
  ask?: boolean;
}) {
  const [armed, setArmed] = useState(false);

  useEffect(() => {
    if (!armed) return;
    const timer = window.setTimeout(() => setArmed(false), CONFIRM_MS);
    return () => window.clearTimeout(timer);
  }, [armed]);

  return (
    <button
      type="button"
      disabled={disabled}
      title={armed ? "Click again to confirm" : title}
      onClick={(e) => {
        e.stopPropagation();
        setArmed(ask && !armed);
        if (armed || !ask) onConfirm();
      }}
      className={
        armed
          ? "rounded-[5px] border border-rose-500/40 bg-rose-500/15 px-1.5 py-0.5 text-[10px] font-medium text-rose-200 transition-colors hover:bg-rose-500/25"
          : className
      }
    >
      {armed ? confirmLabel : children}
    </button>
  );
}
