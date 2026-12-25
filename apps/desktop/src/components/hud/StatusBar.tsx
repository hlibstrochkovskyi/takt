import { ROAD_LEGENDS } from "../../map/roadColors";
import { useStoreFields } from "../../store/appStore";
import { Dot } from "../ui";

const BOX =
  "pointer-events-auto h-6 items-center rounded-[5px] border border-white/[0.08] bg-[#111215]/92 px-2.5 text-[10.5px] text-[var(--takt-text-2)]";
const SEPARATOR = <span className="text-white/20">·</span>;
/** Streets steeper than this are hard for buses and cyclists. In percent. */
const STEEP = 6;

const DEMAND_LEGEND = [
  { label: "Housing", color: "#f59e0b" },
  { label: "Jobs", color: "#22d3ee" },
];

/** Position under the pointer and the meaning of the colours on the map. */
export function StatusBar() {
  const { activeCity } = useStoreFields("activeCity");
  return (
    <div className="flex items-center justify-between gap-2 pr-12">
      <PointerReadout />
      {activeCity && <Legend />}
    </div>
  );
}

function PointerReadout() {
  const { activeCity, simResult, hoverInfo } = useStoreFields(
    "activeCity",
    "simResult",
    "hoverInfo",
  );
  if (!hoverInfo) {
    const hint = !activeCity
      ? "Open a saved city, demo city, or import an area to begin"
      : simResult
        ? "Space play · X x-ray · Click road, station, or vehicle"
        : "Run 24h to simulate · X x-ray";
    return <div className={`flex ${BOX}`}>{hint}</div>;
  }
  const { lat, lon, elev_m, slope_pct } = hoverInfo;
  return (
    <div className={`flex gap-2 font-mono tabular-nums ${BOX}`}>
      <span className="text-[var(--takt-text)]">
        {lat.toFixed(4)}, {lon.toFixed(4)}
      </span>
      {SEPARATOR}
      <span>{elev_m.toFixed(0)} m</span>
      {SEPARATOR}
      <span className={slope_pct > STEEP ? "text-rose-400" : ""}>{slope_pct.toFixed(1)}%</span>
    </div>
  );
}

function Legend() {
  const { colorMode, layers, simResult } = useStoreFields("colorMode", "layers", "simResult");
  return (
    <div className={`hidden md:flex gap-2.5 ${BOX}`}>
      <LegendItems items={ROAD_LEGENDS[colorMode]} />
      {layers.h3Hexes && simResult && (
        <>
          {SEPARATOR}
          <LegendItems items={DEMAND_LEGEND} />
        </>
      )}
    </div>
  );
}

function LegendItems({ items }: { items: { label: string; color: string }[] }) {
  return items.map(({ label, color }) => (
    <span key={label} className="flex items-center gap-1">
      <Dot color={color} /> {label}
    </span>
  ));
}
