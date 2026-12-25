import type { SimMetrics } from "../../ipc/types";
import { useAppStore } from "../../store/appStore";

const WIDTH = 240;
const HEIGHT = 58;
const SLOT = WIDTH / 24;

/** Departures per hour as bars and the average speed of cars as a line. */
export function HourlyChart({ metrics }: { metrics: SimMetrics }) {
  const currentHour = useAppStore((s) => Math.min(23, Math.floor(s.simTimeSec / 3600)));
  const { hourly_departures: departures, hourly_avg_speed_kmh: speeds } = metrics;
  const mostDepartures = Math.max(1, ...departures);
  // Without departures the speed of an hour rests on a few late trips.
  const isShown = (hour: number) => speeds[hour] > 0 && departures[hour] > 0;
  const topSpeed = Math.max(0, ...speeds.filter((_, hour) => isShown(hour)));
  const center = (hour: number) => (hour + 0.5) * SLOT;

  const speedLines: string[][] = [[]];
  speeds.forEach((speed, hour) => {
    if (!isShown(hour)) {
      speedLines.push([]);
      return;
    }
    const y = HEIGHT - 4 - (speed / Math.max(10, topSpeed)) * (HEIGHT - 10);
    speedLines[speedLines.length - 1].push(`${center(hour).toFixed(1)},${y.toFixed(1)}`);
  });

  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between text-[10.5px]">
        <span className="text-[var(--takt-text-2)]">24h Departures &amp; Speed</span>
        <span className="font-mono text-[var(--takt-text)] tabular-nums">
          {topSpeed > 0 ? `${topSpeed.toFixed(0)} km/h peak` : "—"}
        </span>
      </div>
      <div className="rounded-[5px] border border-white/[0.08] bg-[var(--takt-well)] px-1.5 py-1">
        <svg
          viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
          preserveAspectRatio="none"
          className="h-14 w-full block"
          aria-label="Hourly departures and average car speed"
        >
          <line
            x1={center(currentHour)}
            y1={0}
            x2={center(currentHour)}
            y2={HEIGHT}
            stroke="rgba(238, 240, 244, 0.25)"
            strokeWidth={1}
            strokeDasharray="2 2"
          />
          {departures.map((count, hour) => {
            const height = (count / mostDepartures) * (HEIGHT - 8);
            return (
              <rect
                key={hour}
                x={hour * SLOT + 0.75}
                y={HEIGHT - 2 - height}
                width={SLOT - 1.5}
                height={height}
                rx={1}
                fill={`rgba(238, 240, 244, ${hour === currentHour ? 0.34 : 0.16})`}
              />
            );
          })}
          {speedLines
            .filter((points) => points.length > 0)
            .map((points, i) => (
              <polyline
                key={i}
                fill="none"
                stroke="#eef0f4"
                strokeWidth={1.4}
                vectorEffect="non-scaling-stroke"
                strokeLinecap="round"
                strokeLinejoin="round"
                points={points.join(" ")}
              />
            ))}
        </svg>
      </div>
      <div className="flex items-center justify-between font-mono text-[9.5px] text-[var(--takt-text-3)] tabular-nums">
        {["00h", "06h", "12h", "18h", "23h"].map((label) => (
          <span key={label}>{label}</span>
        ))}
      </div>
      <div className="flex items-center justify-between text-[10px] text-[var(--takt-text-3)]">
        <span className="flex items-center gap-1">
          <span className="inline-block h-2 w-2 rounded-[1px] bg-white/25" />
          Flow (max {mostDepartures.toLocaleString()}/h)
        </span>
        <span className="flex items-center gap-1">
          <span className="inline-block h-[1.5px] w-3 bg-[var(--takt-chalk)]" />
          Speed (km/h)
        </span>
      </div>
    </div>
  );
}
