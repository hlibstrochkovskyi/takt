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

  return (
    <div className="pointer-events-auto mx-auto flex w-full max-w-2xl items-center gap-3 rounded-xl border border-zinc-800/90 bg-zinc-950/90 px-3.5 py-2 backdrop-blur-md shadow-2xl">
      <button
        onClick={() => setIsPlaying(!isPlaying)}
        className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-sky-500 text-zinc-950 hover:bg-sky-400 transition-colors"
        title={isPlaying ? "Pause timeline" : "Play 24h simulation"}
      >
        {isPlaying ? <Pause className="h-4 w-4" /> : <Play className="h-4 w-4 ml-0.5" />}
      </button>

      <div className="w-14 shrink-0 font-mono text-sm font-semibold text-sky-300">
        {formatClock(simTimeSec)}
      </div>

      <div className="flex flex-1 flex-col gap-0.5">
        <input
          type="range"
          min={0}
          max={86399}
          step={60}
          value={Math.floor(simTimeSec)}
          onChange={(e) => setSimTimeSec(Number(e.target.value))}
          className="h-1.5 w-full cursor-pointer accent-sky-400"
        />
        <div className="flex justify-between font-mono text-[9px] text-zinc-500">
          <span>00:00</span>
          <button
            onClick={() => setSimTimeSec(8 * 3600)}
            className="text-amber-400 hover:text-amber-300"
          >
            AM Peak (08:00)
          </button>
          <button
            onClick={() => setSimTimeSec(12.5 * 3600)}
            className="hover:text-zinc-300"
          >
            12:30
          </button>
          <button
            onClick={() => setSimTimeSec(17.5 * 3600)}
            className="text-rose-400 hover:text-rose-300"
          >
            PM Peak (17:30)
          </button>
          <span>23:59</span>
        </div>
      </div>

      <div className="flex items-center gap-1 border-l border-zinc-800 pl-2.5">
        {SPEEDS.map((spd) => (
          <button
            key={spd}
            onClick={() => setPlaybackSpeed(spd)}
            className={`rounded px-1.5 py-0.5 font-mono text-[10px] transition-colors ${
              playbackSpeed === spd
                ? "bg-zinc-700 text-white"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            {spd}x
          </button>
        ))}
      </div>

      <div className="hidden sm:block border-l border-zinc-800 pl-2.5 font-mono text-[11px] text-zinc-300 whitespace-nowrap">
        {hourSpeed > 0 ? `${hourSpeed.toFixed(1)} km/h` : "-- km/h"}
      </div>
    </div>
  );
}
