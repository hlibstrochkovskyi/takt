import { X } from "lucide-react";
import { useState } from "react";
import type { ObjectiveWeights, TransitMode } from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { formatUsdM } from "../../utils/format";
import {
  FoldButton,
  MODE_COLORS,
  MODE_LABELS,
  PrecisionSlider,
  SectionHeader,
  SegmentedControl,
  ToggleSwitch,
} from "../ui";

const MODES: TransitMode[] = ["Bus", "Brt", "Tram", "Metro"];

const WEIGHTS: [keyof ObjectiveWeights, string][] = [
  ["travel_time", "Travel Time"],
  ["transit_share", "Transit Share"],
  ["npv_cost", "Low NPV Cost"],
  ["equity_p90", "Equity (P90)"],
  ["co2_reduction", "CO₂ Reduction"],
];

const HORIZONS = ["20", "25", "30"].map((years) => ({ value: years, label: `${years}y` }));

export function BudgetSettings({ lockedLines }: { lockedLines: number }) {
  const { econParams, updateEconParams } = useStoreFields("econParams", "updateEconParams");
  return (
    <div className="space-y-2.5">
      <SectionHeader
        title="Budget"
        right={
          lockedLines > 0 && (
            <span className="font-mono text-[10px] text-[var(--takt-text-2)] tabular-nums">
              {lockedLines} locked
            </span>
          )
        }
      />
      <SegmentedControl
        size="xs"
        ariaLabel="Budget mode"
        value={econParams.realistic_budget ? "budgeted" : "sandbox"}
        onChange={(mode) => updateEconParams({ realistic_budget: mode === "budgeted" })}
        options={[
          { value: "sandbox", label: "Unconstrained" },
          { value: "budgeted", label: "Capped" },
        ]}
      />
      {econParams.realistic_budget && (
        <div className="space-y-2 pt-0.5">
          <PrecisionSlider
            compact
            label="CAPEX Ceiling"
            valueDisplay={formatUsdM(econParams.max_capex_m, 0)}
            value={econParams.max_capex_m}
            min={40}
            max={8000}
            step={40}
            editUnit="M"
            onChange={(max_capex_m) => updateEconParams({ max_capex_m })}
          />
          <PrecisionSlider
            compact
            label="Net Annual OPEX"
            valueDisplay={`${formatUsdM(econParams.max_annual_opex_m, 0)}/yr`}
            value={econParams.max_annual_opex_m}
            min={5}
            max={500}
            step={5}
            editUnit="M"
            onChange={(max_annual_opex_m) => updateEconParams({ max_annual_opex_m })}
          />
        </div>
      )}
      <div className="grid grid-cols-2 items-end gap-3">
        <PrecisionSlider
          compact
          label="Fare per trip"
          valueDisplay={`$${econParams.fare_per_boarding_usd.toFixed(2)}`}
          value={econParams.fare_per_boarding_usd}
          min={0}
          max={5}
          step={0.25}
          editUnit="$"
          onChange={(fare) =>
            updateEconParams({ fare_per_boarding_usd: fare, include_farebox_revenue: fare > 0 })
          }
        />
        <div className="space-y-1">
          <span className="block text-[11px] text-[var(--takt-text-2)]">Horizon</span>
          <SegmentedControl
            size="xs"
            ariaLabel="Analysis horizon years"
            value={String(econParams.horizon_years)}
            onChange={(years) => updateEconParams({ horizon_years: Number(years) })}
            options={HORIZONS}
          />
        </div>
      </div>
    </div>
  );
}

export function CordonSettings() {
  const s = useStoreFields(
    "cordonEnabled",
    "cordonTollUsd",
    "cordonRadiusM",
    "setCordonEnabled",
    "setCordonTollUsd",
    "setCordonRadiusM",
  );
  return (
    <div className="space-y-2">
      <SectionHeader
        title="Cordon Pricing"
        right={
          <ToggleSwitch
            ariaLabel="Enable cordon pricing"
            checked={s.cordonEnabled}
            onChange={s.setCordonEnabled}
          />
        }
      />
      {s.cordonEnabled && (
        <div className="grid grid-cols-2 gap-3 pt-0.5">
          <PrecisionSlider
            compact
            label="Toll"
            valueDisplay={`$${s.cordonTollUsd.toFixed(0)}`}
            value={s.cordonTollUsd}
            min={2}
            max={25}
            step={1}
            editUnit="$"
            onChange={s.setCordonTollUsd}
          />
          <PrecisionSlider
            compact
            label="Radius"
            valueDisplay={`${(s.cordonRadiusM / 1000).toFixed(1)} km`}
            value={s.cordonRadiusM}
            min={400}
            max={3500}
            step={100}
            editUnit="m"
            onChange={s.setCordonRadiusM}
          />
        </div>
      )}
    </div>
  );
}

export function SearchSettings({ busy }: { busy: boolean }) {
  const s = useStoreFields(
    "optAllowedModes",
    "optMaxNewLines",
    "optIterations",
    "bikeAccessEnabled",
    "parkAndRideEnabled",
    "toggleOptMode",
    "setOptMaxNewLines",
    "setOptIterations",
    "setTransitAccess",
  );
  return (
    <div className="space-y-2">
      <SectionHeader title="Modes & Search" />
      <div className="grid grid-cols-4 gap-1">
        {MODES.map((mode) => {
          const on = s.optAllowedModes.includes(mode);
          return (
            <button
              key={mode}
              type="button"
              aria-pressed={on}
              onClick={() => s.toggleOptMode(mode)}
              className={`flex items-center justify-center gap-1.5 rounded-[5px] border py-1 text-[10.5px] font-medium transition-colors ${
                on
                  ? "border-white/[0.18] bg-[var(--takt-active)] text-[var(--takt-text)]"
                  : "border-white/[0.07] bg-transparent text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
              }`}
            >
              <span
                className="h-1.5 w-1.5 rounded-full transition-opacity"
                style={{ backgroundColor: MODE_COLORS[mode], opacity: on ? 1 : 0.3 }}
              />
              {MODE_LABELS[mode]}
            </button>
          );
        })}
      </div>
      <div className="grid grid-cols-2 gap-3">
        <PrecisionSlider
          compact
          label="Max Lines"
          valueDisplay={s.optMaxNewLines}
          value={s.optMaxNewLines}
          min={2}
          max={60}
          step={1}
          onChange={s.setOptMaxNewLines}
        />
        <PrecisionSlider
          compact
          label="Iterations"
          valueDisplay={s.optIterations}
          value={s.optIterations}
          min={16}
          max={200}
          step={8}
          onChange={s.setOptIterations}
        />
      </div>
      <div className="flex items-center justify-between gap-2 pt-0.5">
        <ToggleSwitch
          label="Bike+Ride"
          checked={s.bikeAccessEnabled}
          disabled={busy}
          onChange={(bike) => void s.setTransitAccess({ bike })}
        />
        <ToggleSwitch
          label="Park & Ride"
          checked={s.parkAndRideEnabled}
          disabled={busy}
          onChange={(pnr) => void s.setTransitAccess({ pnr })}
        />
      </div>
    </div>
  );
}

export function VerifySetting() {
  const { optVerify, isOptimizing, setOptVerify } = useStoreFields(
    "optVerify",
    "isOptimizing",
    "setOptVerify",
  );
  return (
    <div title="Simulates a full day with every proposal, so that the results do not rest on the estimates of the search. Takes about as long as a few 24h runs.">
      <ToggleSwitch
        label="Simulate proposals (24h)"
        checked={optVerify}
        disabled={isOptimizing}
        onChange={setOptVerify}
      />
    </div>
  );
}

export function WeightSettings() {
  const { optWeights, setOptWeight } = useStoreFields("optWeights", "setOptWeight");
  const [open, setOpen] = useState(false);
  const percent = (key: keyof ObjectiveWeights) => Math.round(optWeights[key] * 100);
  return (
    <div>
      <FoldButton
        open={open}
        onToggle={() => setOpen(!open)}
        title="Objective Weights"
        right={WEIGHTS.map(([key]) => percent(key)).join("/")}
      />
      {open && (
        <div className="mt-2 space-y-1.5">
          {WEIGHTS.map(([key, label]) => (
            <PrecisionSlider
              key={key}
              compact
              label={label}
              valueDisplay={percent(key)}
              value={percent(key)}
              min={0}
              max={100}
              step={5}
              onChange={(value) => setOptWeight(key, value / 100)}
            />
          ))}
        </div>
      )}
    </div>
  );
}

/** A trained policy can add one more start to the search. */
export function PolicySetting() {
  const s = useStoreFields(
    "loadedPolicy",
    "useRlPolicy",
    "isOptimizing",
    "setUseRlPolicy",
    "loadPolicyFromDisk",
    "unloadPolicy",
  );
  return (
    <div className="flex items-center justify-between gap-2 text-[11px]">
      <span className="text-[var(--takt-text-2)] shrink-0">Policy</span>
      {s.loadedPolicy ? (
        <div className="flex min-w-0 items-center gap-1.5">
          <ToggleSwitch
            ariaLabel="Use loaded policy"
            checked={s.useRlPolicy}
            disabled={s.isOptimizing}
            onChange={s.setUseRlPolicy}
          />
          <span className="truncate font-mono text-[10.5px] text-[var(--takt-text)]">
            {s.loadedPolicy.name}
          </span>
          <button
            type="button"
            aria-label="Unload policy"
            disabled={s.isOptimizing}
            onClick={() => void s.unloadPolicy()}
            className="takt-btn-ghost rounded p-0.5 disabled:opacity-40"
            title="Unload policy"
          >
            <X className="h-3 w-3" strokeWidth={1.6} />
          </button>
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <span className="text-[var(--takt-text-3)]">None</span>
          <button
            type="button"
            disabled={s.isOptimizing}
            onClick={() => void s.loadPolicyFromDisk()}
            className="takt-btn-secondary rounded-[5px] px-2 py-0.5 text-[10.5px] font-medium disabled:opacity-40"
          >
            Load .onnx
          </button>
        </div>
      )}
    </div>
  );
}
