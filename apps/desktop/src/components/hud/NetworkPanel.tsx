import { ChevronDown, ChevronRight, Lock, Trash2, Unlock, X } from "lucide-react";
import { useState } from "react";
import type { TransitLineDto, TransitNetworkSnapshotDto } from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { ConfirmButton, Dot, SectionHeader } from "../ui";

const SHOWN_ISSUES = 10;
/** Headways that a click on the headway goes through, in minutes. */
const HEADWAYS_MIN = [3, 5, 7, 10];
const IMPORT_BUTTON =
  "takt-btn-secondary rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium disabled:opacity-40";

export function NetworkPanel() {
  const { transitSnapshot: network, gtfsStatusMessage } = useStoreFields(
    "transitSnapshot",
    "gtfsStatusMessage",
  );
  return (
    <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
      <SectionHeader
        title={`Network (${network?.lines.length ?? 0})`}
        right={<NetworkButtons network={network} />}
      />
      {gtfsStatusMessage && (
        <div className="rounded-[5px] border border-white/[0.09] bg-white/[0.04] px-2 py-1 text-[10.5px] text-[var(--takt-text-2)]">
          {gtfsStatusMessage}
        </div>
      )}
      {network && network.lines.length > 0 ? (
        <>
          <ValidationStatus network={network} />
          <div className="max-h-56 divide-y divide-white/[0.06] overflow-y-auto rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
            {network.lines.map((line) => (
              <LineRow key={line.id} line={line} />
            ))}
          </div>
        </>
      ) : (
        <div className="rounded-[5px] border border-dashed border-white/[0.1] px-3 py-3 text-center text-[11px] text-[var(--takt-text-3)]">
          No lines yet. Pick Metro, Tram, BRT, or Bus above, or import GTFS.
        </div>
      )}
      {network && network.depots.length > 0 && <DepotList network={network} />}
    </div>
  );
}

function NetworkButtons({ network }: { network: TransitNetworkSnapshotDto | null }) {
  const s = useStoreFields(
    "isImportingOsm",
    "isOptimizing",
    "isSimulating",
    "isIngesting",
    "importOsmTransit",
    "importGtfs",
    "clearTransitNetwork",
  );
  const busy = s.isImportingOsm || s.isOptimizing || s.isSimulating || s.isIngesting;
  const hasLines = network !== null && network.lines.length > 0;
  const replaces = hasLines || (network !== null && network.depots.length > 0);
  return (
    <div className="flex items-center gap-1">
      <ConfirmButton
        ask={replaces}
        disabled={busy}
        onConfirm={() => void s.importOsmTransit()}
        confirmLabel="Replace?"
        className={IMPORT_BUTTON}
        title={`${replaces ? "Replace the network with" : "Import"} the existing tram and rail lines from OpenStreetMap, locked for the optimizer`}
      >
        {s.isImportingOsm ? "OSM…" : "+ OSM"}
      </ConfirmButton>
      <button
        type="button"
        disabled={busy}
        onClick={() => void s.importGtfs()}
        className={IMPORT_BUTTON}
        title="Import GTFS Static .zip feed"
      >
        + GTFS
      </button>
      {hasLines && (
        <ConfirmButton
          onConfirm={() => void s.clearTransitNetwork()}
          confirmLabel="Clear all?"
          title="Clear transit network"
          className="takt-btn-ghost rounded p-1 hover:text-rose-300"
        >
          <Trash2 className="h-3 w-3" strokeWidth={1.6} />
        </ConfirmButton>
      )}
    </div>
  );
}

function ValidationStatus({ network }: { network: TransitNetworkSnapshotDto }) {
  const [open, setOpen] = useState(false);
  const { error_count: errors, warning_count: warnings, issues } = network.validation;
  const [text, color] =
    errors > 0
      ? [`${errors} Errors`, "bg-rose-400"]
      : warnings > 0
        ? [`${warnings} Warnings`, "bg-amber-400"]
        : ["Valid", "bg-emerald-400"];
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className="flex w-full items-center justify-between rounded-[5px] border border-white/[0.08] bg-[var(--takt-well)] px-2 py-1 text-[10.5px] transition-colors hover:border-white/[0.16]"
      >
        <span className="flex items-center gap-1.5 font-medium">
          <span className={`h-1.5 w-1.5 rounded-full ${color}`} />
          <span className="text-[var(--takt-text)]">{text}</span>
        </span>
        <span className="flex items-center gap-1 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
          {network.depots.length} depots
          {issues.length > 0 && <Chevron className="h-3 w-3" strokeWidth={1.6} />}
        </span>
      </button>
      {open && issues.length > 0 && (
        <div className="max-h-28 space-y-0.5 overflow-y-auto text-[10.5px]">
          {issues.slice(0, SHOWN_ISSUES).map((issue, i) => (
            <div
              key={i}
              className={`truncate rounded-[4px] px-1.5 py-0.5 ${
                issue.severity === "Error"
                  ? "bg-rose-500/12 text-rose-200"
                  : "bg-amber-500/12 text-amber-200"
              }`}
              title={issue.message}
            >
              {issue.message}
            </div>
          ))}
          {issues.length > SHOWN_ISSUES && (
            <div className="px-1.5 py-0.5 text-[10px] text-[var(--takt-text-3)]">
              +{issues.length - SHOWN_ISSUES} more issues
            </div>
          )}
        </div>
      )}
    </>
  );
}

function LineRow({ line }: { line: TransitLineDto }) {
  const s = useStoreFields("selectedLineId", "selectLineForProfile", "removeTransitLine");
  const selected = s.selectedLineId === line.id;
  return (
    <div
      className={`group px-2 py-1.5 transition-colors ${
        selected ? "bg-white/[0.08]" : "hover:bg-white/[0.04]"
      }`}
    >
      <div className="flex items-center justify-between gap-1">
        <button
          type="button"
          onClick={() => void s.selectLineForProfile(selected ? null : line.id)}
          className="flex flex-1 items-center gap-1.5 text-left min-w-0"
          title="Open longitudinal elevation profile"
        >
          <Dot color={`rgb(${line.color.join(",")})`} className="h-2 w-2" />
          <span className="truncate text-[11.5px] font-medium text-[var(--takt-text)]">
            {line.name}
          </span>
          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
            {line.length_km.toFixed(1)}km
          </span>
        </button>
        <HeadwayButton line={line} />
        {line.mode === "Tram" && <OwnLaneButton line={line} />}
        <LockButton line={line} />
        <button
          type="button"
          aria-label={`Delete ${line.name}`}
          onClick={() => void s.removeTransitLine(line.id)}
          className="rounded p-0.5 text-[var(--takt-text-3)] opacity-45 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 hover:text-rose-300"
          title="Delete line"
        >
          <Trash2 className="h-3 w-3" strokeWidth={1.6} />
        </button>
      </div>
      <div className="mt-0.5 flex justify-between pl-3.5 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
        <span>
          {line.stop_count} stops · {line.one_way_time_min.toFixed(0)}m · {line.total_fleet} veh
        </span>
        <span>
          {line.mode === "Metro"
            ? `-${line.max_depth_m.toFixed(0)}m`
            : `${line.max_grade_pct.toFixed(1)}%`}
        </span>
      </div>
    </div>
  );
}

function HeadwayButton({ line }: { line: TransitLineDto }) {
  const { updateLineHeadway } = useStoreFields("updateLineHeadway");
  const minutes = Math.round(line.peak_headway_s / 60);
  const next = HEADWAYS_MIN.find((m) => m > minutes) ?? HEADWAYS_MIN[0];
  const hasTimetable = line.scheduled_runs > 0;
  return (
    <button
      type="button"
      disabled={hasTimetable}
      onClick={() => void updateLineHeadway(line.id, next * 60)}
      className="rounded-[4px] border border-white/[0.08] bg-white/[0.05] px-1 py-0.5 font-mono text-[10px] text-[var(--takt-text-2)] tabular-nums hover:border-white/20 hover:text-[var(--takt-text)]"
      title={
        hasTimetable
          ? "Imported directional GTFS schedule"
          : `Click to cycle peak headway (${HEADWAYS_MIN.join(" / ")} min)`
      }
    >
      {hasTimetable ? `${line.scheduled_runs} runs` : `${minutes}m`}
    </button>
  );
}

function OwnLaneButton({ line }: { line: TransitLineDto }) {
  const { toggleLineDedicated } = useStoreFields("toggleLineDedicated");
  return (
    <button
      type="button"
      aria-pressed={line.dedicated_lane}
      onClick={() => void toggleLineDedicated(line.id, !line.dedicated_lane)}
      className={`rounded-[4px] px-1 py-0.5 text-[9.5px] font-medium ${
        line.dedicated_lane
          ? "bg-white/[0.14] text-[var(--takt-text)]"
          : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
      }`}
      title="Toggle exclusive right-of-way lane"
    >
      ROW
    </button>
  );
}

function LockButton({ line }: { line: TransitLineDto }) {
  const { toggleLineLock } = useStoreFields("toggleLineLock");
  const Icon = line.locked ? Lock : Unlock;
  return (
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
      <Icon className="h-3 w-3" strokeWidth={1.6} />
    </button>
  );
}

function DepotList({ network }: { network: TransitNetworkSnapshotDto }) {
  const { removeDepot } = useStoreFields("removeDepot");
  return (
    <div className="space-y-0.5 pt-0.5">
      {network.depots.map((depot) => (
        <div
          key={depot.id}
          className="group flex items-center justify-between rounded-[4px] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--takt-text-2)] hover:bg-white/[0.04] tabular-nums"
        >
          <span className="truncate">
            {depot.name} · {depot.capacity_vehicles} veh
          </span>
          <button
            type="button"
            aria-label={`Remove ${depot.name}`}
            onClick={() => void removeDepot(depot.id)}
            className="text-[var(--takt-text-3)] opacity-50 group-hover:opacity-100 group-focus-within:opacity-100 hover:text-rose-300"
          >
            <X className="h-3 w-3" strokeWidth={1.6} />
          </button>
        </div>
      ))}
    </div>
  );
}
