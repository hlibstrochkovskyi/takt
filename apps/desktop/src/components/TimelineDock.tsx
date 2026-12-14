import { Pause, Play } from "lucide-react";
import { useAppStore } from "../store/appStore";

function formatClock(sec: number): string {
  const s = ((Math.floor(sec) % 86400) + 86400) % 86400;
  const hh = Math.floor(s / 3600);
  const mm = Math.floor((s % 3600) / 60);
  return `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;
}

const SPEEDS = [30, 120, 360, 900];

const TIME_STOPS = [
  { label: "00:00", sec: 0, pct: 0, align: "left" as const, peak: false },
  { label: "08:00 AM", sec: 8 * 3600, pct: (8 / 24) * 100, align: "center" as const, peak: true },
  { label: "12:30", sec: 12.5 * 3600, pct: (12.5 / 24) * 100, align: "center" as const, peak: false },
  { label: "17:30 PM", sec: 17.5 * 3600, pct: (17.5 / 24) * 100, align: "center" as const, peak: true },
  { label: "23:59", sec: 86340, pct: 100, align: "right" as const, peak: false },
];

export function TimelineDock() {
  const simResult = useAppStore((s) => s.simResult);
  const simTimeSec = useAppStore((s) => s.simTimeSec);
  const isPlaying = useAppStore((s) => s.isPlaying);
  const playbackSpeed = useAppStore((s) => s.playbackSpeed);
  const setSimTimeSec = useAppStore((s) => s.setSimTimeSec);
  const setIsPlaying = useAppStore((s) => s.setIsPlaying);
  const setPlaybackSpeed = useAppStore((s) => s.setPlaybackSpeed);

  if (!simResult) return null;

  const currentHour = Math.min(23, Math.floor(simTimeSec / 3600));
  const hourSpeed = simResult.metrics.hourly_avg_speed_kmh[currentHour] ?? 0;
  const pct = (simTimeSec / 86399) * 100;

  return (
    <div className="takt-panel pointer-events-auto mx-auto flex h-11 w-full max-w-[640px] items-center gap-3 rounded-[8px] px-3">
      <button
        type="button"
        onClick={() => setIsPlaying(!isPlaying)}
        aria-label={isPlaying ? "Pause simulation playback" : "Play simulation playback"}
        className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] border transition-colors ${
          isPlaying
            ? "border-white/30 bg-[var(--takt-active)] text-[var(--takt-text)]"
            : "takt-btn-secondary"
        }`}
        title={isPlaying ? "Pause (Space)" : "Play (Space)"}
      >
        {isPlaying ? (
          <Pause className="h-3.5 w-3.5" strokeWidth={2} />
        ) : (
          <Play className="h-3.5 w-3.5 ml-0.5" strokeWidth={2} />
        )}
      </button>

      <div className="w-11 shrink-0 font-mono text-[13px] font-medium text-[var(--takt-text)] tabular-nums">
        {formatClock(simTimeSec)}
      </div>

      {/* Proportionally aligned 24h NLE Scrubber */}
      <div className="flex flex-1 flex-col justify-center">
        <div className="relative flex h-4 items-center">
          <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.12]" />
          {/* 08:00 AM & 17:30 PM peak ticks */}
          <div
            className="pointer-events-none absolute h-2 w-[1px] bg-white/40"
            style={{ left: `${(8 / 24) * 100}%` }}
          />
          <div
            className="pointer-events-none absolute h-2 w-[1px] bg-white/40"
            style={{ left: `${(17.5 / 24) * 100}%` }}
          />
          <div
            className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[var(--takt-chalk)]"
            style={{ width: `${pct}%` }}
          />
          <input
            type="range"
            aria-label="Simulation time of day"
            min={0}
            max={86399}
            step={60}
            value={Math.floor(simTimeSec)}
            onChange={(e) => setSimTimeSec(Number(e.target.value))}
            className="takt-range relative z-10 w-full"
          />
        </div>
        <div className="relative h-3.5 font-mono text-[9.5px] tabular-nums">
          {TIME_STOPS.map((stop) => (
            <button
              key={stop.label}
              type="button"
              onClick={() => setSimTimeSec(stop.sec)}
              style={{
                left: `${stop.pct}%`,
                transform:
                  stop.align === "center"
                    ? "translateX(-50%)"
                    : stop.align === "right"
                      ? "translateX(-100%)"
                      : undefined,
              }}
              className={`absolute top-0 whitespace-nowrap transition-colors ${
                stop.peak
                  ? "text-[var(--takt-text-2)] hover:text-[var(--takt-text)]"
                  : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
              }`}
            >
              {stop.label}
            </button>
          ))}
        </div>
      </div>

      {/* Speed selector */}
      <div
        role="group"
        aria-label="Playback speed"
        className="flex items-center gap-0.5 border-l border-white/[0.08] pl-2.5"
      >
        {SPEEDS.map((spd) => (
          <button
            key={spd}
            type="button"
            aria-pressed={playbackSpeed === spd}
            onClick={() => setPlaybackSpeed(spd)}
            className={`rounded-[4px] px-1.5 py-0.5 font-mono text-[10px] tabular-nums transition-colors ${
              playbackSpeed === spd
                ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
                : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
            }`}
          >
            {spd}×
          </button>
        ))}
      </div>

      <div className="hidden sm:block w-16 text-right border-l border-white/[0.08] pl-2.5 font-mono text-[11px] text-[var(--takt-text-2)] tabular-nums whitespace-nowrap">
        {hourSpeed > 0 ? `${hourSpeed.toFixed(1)} km/h` : "—"}
      </div>
    </div>
  );
}
