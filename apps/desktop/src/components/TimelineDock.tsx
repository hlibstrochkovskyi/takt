import { Pause, Play } from "lucide-react";
import { useStoreFields } from "../store/appStore";
import { formatClock } from "../utils/format";

const DAY_S = 86_400;
/** Seconds of the day per second. */
const SPEEDS = [30, 120, 360, 900];

const percentOf = (seconds: number) => `${(seconds / DAY_S) * 100}%`;

const STOPS = [
  { at: 0, shift: undefined },
  { at: 8 * 3600, shift: "translateX(-50%)", isPeak: true },
  { at: 12.5 * 3600, shift: "translateX(-50%)" },
  { at: 17.5 * 3600, shift: "translateX(-50%)", isPeak: true },
  { at: DAY_S - 60, shift: "translateX(-100%)" },
];

/** Playback of the simulated day. */
export function TimelineDock() {
  const s = useStoreFields("simResult", "simTimeSec", "isPlaying", "setIsPlaying");
  if (!s.simResult) return null;

  const hour = Math.min(23, Math.floor(s.simTimeSec / 3600));
  const speed = s.simResult.metrics.hourly_avg_speed_kmh[hour] ?? 0;
  const Icon = s.isPlaying ? Pause : Play;
  return (
    <div className="takt-panel pointer-events-auto mx-auto flex h-11 w-full max-w-[640px] items-center gap-3 rounded-[8px] px-3">
      <button
        type="button"
        onClick={() => s.setIsPlaying(!s.isPlaying)}
        aria-label={s.isPlaying ? "Pause simulation playback" : "Play simulation playback"}
        className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] border transition-colors ${
          s.isPlaying
            ? "border-white/30 bg-[var(--takt-active)] text-[var(--takt-text)]"
            : "takt-btn-secondary"
        }`}
        title={s.isPlaying ? "Pause (Space)" : "Play (Space)"}
      >
        <Icon className="h-3.5 w-3.5" strokeWidth={2} />
      </button>
      <div className="w-11 shrink-0 font-mono text-[13px] font-medium text-[var(--takt-text)] tabular-nums">
        {formatClock(s.simTimeSec)}
      </div>
      <DaySlider />
      <SpeedButtons />
      <div className="hidden sm:block w-16 text-right border-l border-white/[0.08] pl-2.5 font-mono text-[11px] text-[var(--takt-text-2)] tabular-nums whitespace-nowrap">
        {speed > 0 ? `${speed.toFixed(1)} km/h` : "—"}
      </div>
    </div>
  );
}

function DaySlider() {
  const { simTimeSec, setSimTimeSec } = useStoreFields("simTimeSec", "setSimTimeSec");
  return (
    <div className="flex flex-1 flex-col justify-center">
      <div className="relative flex h-4 items-center">
        <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.12]" />
        {STOPS.filter((stop) => stop.isPeak).map(({ at }) => (
          <div
            key={at}
            className="pointer-events-none absolute h-2 w-[1px] bg-white/40"
            style={{ left: percentOf(at) }}
          />
        ))}
        <div
          className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[var(--takt-chalk)]"
          style={{ width: percentOf(simTimeSec) }}
        />
        <input
          type="range"
          aria-label="Simulation time of day"
          min={0}
          max={DAY_S - 1}
          step={60}
          value={Math.floor(simTimeSec)}
          onChange={(e) => setSimTimeSec(Number(e.target.value))}
          className="takt-range relative z-10 w-full"
        />
      </div>
      <div className="relative h-3.5 font-mono text-[9.5px] tabular-nums">
        {STOPS.map(({ at, shift, isPeak }) => (
          <button
            key={at}
            type="button"
            onClick={() => setSimTimeSec(at)}
            style={{ left: percentOf(at), transform: shift }}
            className={`absolute top-0 whitespace-nowrap transition-colors hover:text-[var(--takt-text)] ${
              isPeak ? "text-[var(--takt-text-2)]" : "text-[var(--takt-text-3)]"
            }`}
          >
            {formatClock(at)}
          </button>
        ))}
      </div>
    </div>
  );
}

function SpeedButtons() {
  const { playbackSpeed, setPlaybackSpeed } = useStoreFields("playbackSpeed", "setPlaybackSpeed");
  return (
    <div
      role="group"
      aria-label="Playback speed"
      className="flex items-center gap-0.5 border-l border-white/[0.08] pl-2.5"
    >
      {SPEEDS.map((speed) => (
        <button
          key={speed}
          type="button"
          aria-pressed={playbackSpeed === speed}
          onClick={() => setPlaybackSpeed(speed)}
          className={`rounded-[4px] px-1.5 py-0.5 font-mono text-[10px] tabular-nums transition-colors ${
            playbackSpeed === speed
              ? "bg-[var(--takt-active)] text-[var(--takt-text)]"
              : "text-[var(--takt-text-3)] hover:text-[var(--takt-text)]"
          }`}
        >
          {speed}×
        </button>
      ))}
    </div>
  );
}
