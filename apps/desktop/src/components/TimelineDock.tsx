import { Pause, Play } from "lucide-react";
import { useAppStore } from "../store/appStore";

function formatClock(sec: number): string {
  const s = ((Math.floor(sec) % 86400) + 86400) % 86400;
  const hh = Math.floor(s / 3600);
  const mm = Math.floor((s % 3600) / 60);
  return `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;
}

const SPEEDS = [30, 120, 360, 900];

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
        className="takt-btn-primary flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px]"
        title={isPlaying ? "Pause (Space)" : "Play (Space)"}
      >
        {isPlaying ? (
          <Pause className="h-3.5 w-3.5" strokeWidth={2} />
        ) : (
          <Play className="h-3.5 w-3.5 ml-0.5" strokeWidth={2} />
        )}
      </button>

      <div className="w-11 shrink-0 font-mono text-[13px] font-medium text-[#eceef2] tabular-nums">
        {formatClock(simTimeSec)}
      </div>

      {/* Precision NLE Scrubber with subtle peak ticks */}
      <div className="flex flex-1 flex-col justify-center gap-0.5">
        <div className="relative flex h-4 items-center">
          <div className="pointer-events-none absolute inset-x-0 h-[2px] rounded-full bg-white/[0.1]" />
          {/* 08:00 AM Peak tick & 17:30 PM Peak tick */}
          <div
            className="pointer-events-none absolute h-2 w-[1px] bg-white/30"
            style={{ left: `${(8 / 24) * 100}%` }}
          />
          <div
            className="pointer-events-none absolute h-2 w-[1px] bg-white/30"
            style={{ left: `${(17.5 / 24) * 100}%` }}
          />
          <div
            className="pointer-events-none absolute left-0 h-[2px] rounded-full bg-[#eceef2]"
            style={{ width: `${pct}%` }}
          />
          <input
            type="range"
            min={0}
            max={86399}
            step={60}
            value={Math.floor(simTimeSec)}
            onChange={(e) => setSimTimeSec(Number(e.target.value))}
            className="takt-range relative z-10 w-full"
          />
        </div>
        <div className="flex justify-between font-mono text-[9px] text-[#5e636e] tabular-nums">
          <button
            type="button"
            onClick={() => setSimTimeSec(0)}
            className="hover:text-[#c7cbd4] transition-colors"
          >
            00:00
          </button>
          <button
            type="button"
            onClick={() => setSimTimeSec(8 * 3600)}
            className="text-[#9499a6] hover:text-[#eceef2] transition-colors"
          >
            08:00 Peak
          </button>
          <button
            type="button"
            onClick={() => setSimTimeSec(12.5 * 3600)}
            className="hover:text-[#c7cbd4] transition-colors"
          >
            12:30
          </button>
          <button
            type="button"
            onClick={() => setSimTimeSec(17.5 * 3600)}
            className="text-[#9499a6] hover:text-[#eceef2] transition-colors"
          >
            17:30 Peak
          </button>
          <button
            type="button"
            onClick={() => setSimTimeSec(23 * 3600)}
            className="hover:text-[#c7cbd4] transition-colors"
          >
            23:00
          </button>
        </div>
      </div>

      {/* Speed segmented selector */}
      <div className="flex items-center gap-0.5 border-l border-white/[0.07] pl-2.5">
        {SPEEDS.map((spd) => (
          <button
            key={spd}
            type="button"
            onClick={() => setPlaybackSpeed(spd)}
            className={`rounded-[4px] px-1.5 py-0.5 font-mono text-[10px] tabular-nums transition-colors ${
              playbackSpeed === spd
                ? "bg-[#252830] text-[#eceef2]"
                : "text-[#6d7380] hover:text-[#c7cbd4]"
            }`}
          >
            {spd}×
          </button>
        ))}
      </div>

      <div className="hidden sm:block w-16 text-right border-l border-white/[0.07] pl-2.5 font-mono text-[11px] text-[#9499a6] tabular-nums whitespace-nowrap">
        {hourSpeed > 0 ? `${hourSpeed.toFixed(1)} km/h` : "—"}
      </div>
    </div>
  );
}
