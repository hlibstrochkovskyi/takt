import { Navigation } from "lucide-react";
import type { ReactNode } from "react";
import type {
  AgentTourDto,
  LoadedCityPayload,
  SelectLinkResultDto,
  TransitStopDto,
} from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { formatClock } from "../../utils/format";
import { CloseButton, Dot, Metric, MODE_COLORS, PRESSED } from "../ui";

/** Details of the road, the station or the person that the user clicked on. */
export function InspectorCards() {
  const { activeCity, selectLinkResult, inspectedStop, inspectedAgent } = useStoreFields(
    "activeCity",
    "selectLinkResult",
    "inspectedStop",
    "inspectedAgent",
  );
  if (selectLinkResult) return <LinkCard link={selectLinkResult} />;
  if (inspectedStop && activeCity) return <StopCard stop={inspectedStop} city={activeCity} />;
  if (inspectedAgent) return <AgentCard agent={inspectedAgent} />;
  return null;
}

function Card({ header, children }: { header: ReactNode; children: ReactNode }) {
  return (
    <div className="takt-panel pointer-events-auto mx-auto w-full max-w-[460px] rounded-[8px] p-3 text-[11px]">
      <div className="mb-2 flex items-center justify-between border-b border-white/[0.07] pb-1.5">
        {header}
      </div>
      {children}
    </div>
  );
}

const METRICS = "grid grid-cols-3 gap-2 font-mono tabular-nums";
const ACTIONS =
  "mt-2.5 flex items-center justify-end gap-1.5 border-t border-white/[0.07] pt-2 font-medium";
const ACTION = "flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px]";

function LinkCard({ link }: { link: SelectLinkResultDto }) {
  const { clearSelectLink, buildLineFromSelectLink } = useStoreFields(
    "clearSelectLink",
    "buildLineFromSelectLink",
  );
  return (
    <Card
      header={
        <>
          <div className="flex items-center gap-2 min-w-0">
            <span className="font-semibold text-[var(--takt-text)] truncate">
              {link.road_class} Link #{link.edge_id}
            </span>
            <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
              {link.compute_ms.toFixed(0)} ms
            </span>
          </div>
          <CloseButton label="Close link inspector" onClick={clearSelectLink} />
        </>
      }
    >
      <div className={METRICS}>
        <Metric label="Completed trips">{link.daily_vehicles.toLocaleString()}</Metric>
        <Metric label="Peak Delay" tone="text-rose-400">
          {(link.peak_congestion_ratio * 100).toFixed(0)}%
        </Metric>
        <Metric label="OD Flows">{link.top_od_pairs.length} pairs</Metric>
      </div>
      {link.suggested_corridor_lonlat.length >= 2 && (
        <div className={ACTIONS}>
          <button
            type="button"
            onClick={() => void buildLineFromSelectLink("Tram")}
            className={`takt-btn-secondary ${ACTION}`}
          >
            <Dot color={MODE_COLORS.Tram} />
            Build Tram
          </button>
          <button
            type="button"
            onClick={() => void buildLineFromSelectLink("Metro")}
            className={`takt-btn-primary ${ACTION}`}
          >
            <Dot color={MODE_COLORS.Metro} />
            Build Metro
          </button>
        </div>
      )}
    </Card>
  );
}

function StopCard({ stop, city }: { stop: TransitStopDto; city: LoadedCityPayload }) {
  const { transitSnapshot, inspectTransitStop, computeIsochroneAt } = useStoreFields(
    "transitSnapshot",
    "inspectTransitStop",
    "computeIsochroneAt",
  );
  const lines = transitSnapshot?.lines.filter((line) => line.stop_ids.includes(stop.id)) ?? [];
  const showReach = () => {
    const { origin, meters_per_deg_lon, meters_per_deg_lat } = city.meta.proj;
    void computeIsochroneAt(
      origin.lon + stop.x / meters_per_deg_lon,
      origin.lat + stop.y / meters_per_deg_lat,
    );
  };
  return (
    <Card
      header={
        <>
          <div className="flex items-center gap-2 min-w-0">
            <Dot color={MODE_COLORS[stop.mode]} className="h-2 w-2" />
            <span className="truncate font-semibold text-[var(--takt-text)]">{stop.name}</span>
            <span className="text-[10.5px] text-[var(--takt-text-3)]">{stop.mode}</span>
          </div>
          <CloseButton label="Close station inspector" onClick={() => inspectTransitStop(null)} />
        </>
      }
    >
      <div className={METRICS}>
        <Metric label="Depth">
          {stop.depth_m > 0.5 ? `-${stop.depth_m.toFixed(0)}m` : "Street"}
        </Metric>
        <Metric label="Access">{Math.round(stop.vertical_access_s)}s</Metric>
        <Metric label="Lines">{lines.map((line) => line.name).join(", ") || "—"}</Metric>
      </div>
      <div className={ACTIONS}>
        <button type="button" onClick={showReach} className={`takt-btn-primary ${ACTION}`}>
          15/30/45m Catchment
        </button>
      </div>
    </Card>
  );
}

function AgentCard({ agent }: { agent: AgentTourDto }) {
  const { followAgent, setFollowAgent, clearInspectedAgent, selectAgentLeg } = useStoreFields(
    "followAgent",
    "setFollowAgent",
    "clearInspectedAgent",
    "selectAgentLeg",
  );
  return (
    <Card
      header={
        <>
          <div className="flex items-center gap-2 font-mono tabular-nums">
            <span className="font-semibold text-[var(--takt-text)]">Agent #{agent.agent_id}</span>
            <span className="text-[10.5px] text-[var(--takt-text-2)]">
              {agent.primary_mode} · {agent.total_daily_travel_min.toFixed(1)} min/day
            </span>
          </div>
          <div className="flex items-center gap-1">
            <button
              type="button"
              aria-pressed={followAgent}
              onClick={() => setFollowAgent(!followAgent)}
              className={`flex items-center gap-1 rounded-[5px] px-2 py-0.5 text-[10.5px] font-medium transition-colors ${
                followAgent ? PRESSED : "takt-btn-secondary"
              }`}
            >
              <Navigation className="h-2.5 w-2.5" strokeWidth={1.6} />
              {followAgent ? "Following" : "Follow"}
            </button>
            <CloseButton label="Close agent inspector" onClick={clearInspectedAgent} />
          </div>
        </>
      }
    >
      <div className="max-h-28 divide-y divide-white/[0.06] overflow-y-auto font-mono text-[10.5px] tabular-nums">
        {agent.legs.map((leg) => (
          <button
            key={leg.trip_id}
            type="button"
            onClick={() => selectAgentLeg(leg.trip_id, leg.departure_s)}
            className={`flex w-full items-center justify-between px-2 py-1 text-left transition-colors ${
              leg.trip_id === agent.selected_trip_id
                ? "bg-white/[0.09] text-[var(--takt-text)]"
                : "text-[var(--takt-text-2)] hover:bg-white/[0.045] hover:text-[var(--takt-text)]"
            }`}
          >
            <span>
              {formatClock(leg.departure_s)} · {leg.purpose}
            </span>
            <span>
              {leg.mode} · {leg.distance_km.toFixed(1)} km ·{" "}
              <strong className="text-[var(--takt-text)]">{leg.duration_min.toFixed(1)}m</strong>
            </span>
          </button>
        ))}
      </div>
    </Card>
  );
}
