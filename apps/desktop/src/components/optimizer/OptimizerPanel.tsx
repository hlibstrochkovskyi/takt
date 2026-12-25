import { useEffect } from "react";
import { useStoreFields } from "../../store/appStore";
import { ProgressBox } from "../ui";
import { Proposals } from "./Proposals";
import {
  BudgetSettings,
  CordonSettings,
  PolicySetting,
  SearchSettings,
  VerifySetting,
  WeightSettings,
} from "./Settings";

/** Settings, progress and proposals of the search for new lines. */
export function OptimizerPanel() {
  const s = useStoreFields(
    "transitSnapshot",
    "isOptimizing",
    "isSimulating",
    "isImportingOsm",
    "optProgress",
    "optResult",
    "runLockAndOptimize",
    "cancelCurrentOptimizer",
    "hydrateRlPolicyStatus",
  );
  const { hydrateRlPolicyStatus } = s;
  useEffect(() => void hydrateRlPolicyStatus(), [hydrateRlPolicyStatus]);

  const lockedLines = s.transitSnapshot?.lines.filter((line) => line.locked).length ?? 0;
  const busy = s.isOptimizing || s.isSimulating || s.isImportingOsm;
  return (
    <div className="space-y-3">
      <div className="space-y-2.5 divide-y divide-white/[0.07] *:not-last:pb-2.5">
        <BudgetSettings lockedLines={lockedLines} />
        <CordonSettings />
        <SearchSettings busy={busy} />
        <VerifySetting />
        <WeightSettings />
        <PolicySetting />
      </div>
      <button
        type="button"
        disabled={busy}
        onClick={() => void s.runLockAndOptimize()}
        className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-semibold disabled:opacity-35"
      >
        {lockedLines > 0 ? `Optimize (${lockedLines} locked)` : "Optimize Network"}
      </button>
      <TrafficNotice />
      {s.isOptimizing && s.optProgress && (
        <ProgressBox
          title={`${s.optProgress.evaluated_candidates} evaluated`}
          progress={s.optProgress}
          onCancel={() => void s.cancelCurrentOptimizer()}
        />
      )}
      {s.optResult && <Proposals result={s.optResult} />}
    </div>
  );
}

/** Without a simulated day, proposals that are not simulated rest on assumed traffic. */
function TrafficNotice() {
  const s = useStoreFields(
    "optVerify",
    "simResult",
    "simStale",
    "isOptimizing",
    "isSimulating",
    "isImportingOsm",
    "run24hSimulation",
  );
  const hasTraffic = s.simResult !== null && !s.simStale;
  if (s.optVerify || hasTraffic || s.isOptimizing || s.isSimulating) return null;
  return (
    <div className="flex items-center justify-between gap-2 rounded-[6px] border border-amber-400/20 bg-amber-500/[0.06] px-2.5 py-1.5">
      <span className="text-[10.5px] leading-snug text-amber-200/85">
        {s.simResult
          ? "The simulated day is outdated. The search will assume the traffic."
          : "No simulated day yet. The search will assume the traffic."}
      </span>
      <button
        type="button"
        disabled={s.isImportingOsm}
        onClick={() => void s.run24hSimulation()}
        className="shrink-0 rounded-[5px] border border-amber-300/30 bg-amber-400/15 px-2 py-1 text-[10.5px] font-medium text-amber-100 hover:bg-amber-400/25 transition-colors disabled:opacity-40"
      >
        Run 24h
      </button>
    </div>
  );
}
