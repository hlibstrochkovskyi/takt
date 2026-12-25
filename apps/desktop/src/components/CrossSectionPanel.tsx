import { X } from "lucide-react";
import type { LineProfileDto, ProfileSampleDto } from "../ipc/types";
import { useStoreFields } from "../store/appStore";
import { Dot } from "./ui";

const WIDTH = 680;
const HEIGHT = 132;
const LEFT = 44;
const RIGHT = 16;
const TOP = 14;
const BOTTOM = 22;
const PLOT_WIDTH = WIDTH - LEFT - RIGHT;
const PLOT_HEIGHT = HEIGHT - TOP - BOTTOM;

/** Steeper lines are marked. In percent, a little above the limits of the planner. */
const GRADE_LIMIT: Partial<Record<LineProfileDto["mode"], number>> = { Metro: 4.05, Tram: 7.5 };
const MAX_STATION_LABELS = 8;

/** Middle of the steepest piece of a line. */
function steepestPoint(samples: ProfileSampleDto[]) {
  let steepest = { grade: 0, dist: 0, z: samples[0].alignment_z_m };
  for (let i = 1; i < samples.length; i++) {
    const [a, b] = [samples[i - 1], samples[i]];
    const run = Math.max(1e-3, b.dist_m - a.dist_m);
    const grade = (Math.abs(b.alignment_z_m - a.alignment_z_m) / run) * 100;
    if (grade > steepest.grade) {
      steepest = {
        grade,
        dist: (a.dist_m + b.dist_m) / 2,
        z: (a.alignment_z_m + b.alignment_z_m) / 2,
      };
    }
  }
  return steepest;
}

/** Start and end of the pieces of a line that lie under water. */
function waterSpans(samples: ProfileSampleDto[], length: number): [number, number][] {
  const spans: [number, number][] = [];
  let start: number | null = null;
  for (const { under_water, dist_m } of samples) {
    if (under_water) {
      start ??= dist_m;
    } else if (start !== null) {
      spans.push([start, dist_m]);
      start = null;
    }
  }
  if (start !== null) spans.push([start, length]);
  return spans;
}

/** Elevation of the ground and of the selected line. */
export function CrossSectionPanel() {
  const { selectedLineProfile: profile } = useStoreFields("selectedLineProfile");
  if (!profile || profile.samples.length < 2) return null;
  const isTooSteep = profile.max_grade_pct > (GRADE_LIMIT[profile.mode] ?? Infinity);
  const water = waterSpans(profile.samples, profile.total_length_m);
  return (
    <div className="takt-panel pointer-events-auto mx-auto w-full max-w-[680px] rounded-[8px] px-3.5 py-2.5">
      <Header profile={profile} isTooSteep={isTooSteep} hasWater={water.length > 0} />
      <ProfileChart profile={profile} isTooSteep={isTooSteep} water={water} />
    </div>
  );
}

function Header({
  profile,
  isTooSteep,
  hasWater,
}: {
  profile: LineProfileDto;
  isTooSteep: boolean;
  hasWater: boolean;
}) {
  const { selectLineForProfile } = useStoreFields("selectLineForProfile");
  const plain = "text-[var(--takt-text)]";
  return (
    <div className="mb-1.5 flex items-center justify-between gap-3">
      <div className="flex items-center gap-2 min-w-0">
        <Dot color={`rgb(${profile.color.join(",")})`} className="h-2 w-2" />
        <span className="truncate text-[12px] font-semibold text-[var(--takt-text)]">
          {profile.name}
        </span>
        <span className="rounded-[4px] bg-white/[0.07] px-1.5 py-0.5 text-[10px] font-medium text-[var(--takt-text-2)]">
          {profile.mode}
        </span>
        <span className="text-[11px] text-[var(--takt-text-3)]">Elevation Profile</span>
      </div>
      <div className="flex items-center gap-3 font-mono text-[10.5px] text-[var(--takt-text-2)] tabular-nums shrink-0">
        <span>
          Max Grade{" "}
          <strong className={isTooSteep ? "text-rose-400" : plain}>
            {profile.max_grade_pct.toFixed(1)}%
          </strong>
        </span>
        {profile.mode === "Metro" && (
          <>
            <span>
              Depth <strong className={plain}>-{profile.max_depth_m.toFixed(0)}m</strong>
            </span>
            <span title="Built from the surface / bored tunnel">
              C&amp;C{" "}
              <strong className={plain}>{(profile.cut_and_cover_m / 1000).toFixed(2)}km</strong>
              {" / "}TBM{" "}
              <strong className={plain}>{(profile.deep_tbm_m / 1000).toFixed(2)}km</strong>
            </span>
          </>
        )}
        {hasWater && <span className="text-sky-300">Water</span>}
        <button
          type="button"
          aria-label="Close elevation profile"
          onClick={() => void selectLineForProfile(null)}
          className="takt-btn-ghost rounded p-0.5"
          title="Close profile"
        >
          <X className="h-3.5 w-3.5" strokeWidth={1.6} />
        </button>
      </div>
    </div>
  );
}

function ProfileChart({
  profile,
  isTooSteep,
  water,
}: {
  profile: LineProfileDto;
  isTooSteep: boolean;
  water: [number, number][];
}) {
  const { samples, stations } = profile;
  const isMetro = profile.mode === "Metro";
  const color = `rgb(${profile.color.join(",")})`;

  const heights = samples.flatMap((s) => [s.surface_z_m, s.alignment_z_m]);
  const lowest = Math.min(...heights);
  const highest = Math.max(...heights);
  const span = Math.max(18, highest - lowest);
  const bottom = lowest - span * 0.14;
  const top = highest + span * 0.16;

  const xOf = (dist: number) => LEFT + (dist / Math.max(1, profile.total_length_m)) * PLOT_WIDTH;
  const yOf = (z: number) => TOP + ((top - z) / (top - bottom)) * PLOT_HEIGHT;
  const pointsOf = (height: (s: ProfileSampleDto) => number) =>
    samples.map((s) => `${xOf(s.dist_m).toFixed(1)},${yOf(height(s)).toFixed(1)}`).join(" ");

  const ground = pointsOf((s) => s.surface_z_m);
  const floor = TOP + PLOT_HEIGHT;
  const steepest = steepestPoint(samples);
  const labelEvery = Math.max(1, Math.ceil(stations.length / MAX_STATION_LABELS));

  return (
    <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} className="h-[124px] w-full select-none">
      {[0, 0.5, 1].map((share) => {
        const y = TOP + share * PLOT_HEIGHT;
        return (
          <g key={share}>
            <line
              x1={LEFT}
              y1={y}
              x2={WIDTH - RIGHT}
              y2={y}
              stroke="rgba(255,255,255,0.07)"
              strokeDasharray="2 3"
            />
            <text
              x={LEFT - 6}
              y={y + 3}
              textAnchor="end"
              fill="#808796"
              fontSize={9.5}
              fontFamily="var(--font-mono)"
            >
              {(top - (top - bottom) * share).toFixed(0)}m
            </text>
          </g>
        );
      })}

      <polygon
        points={`${LEFT},${floor} ${ground} ${WIDTH - RIGHT},${floor}`}
        fill="rgba(255, 255, 255, 0.04)"
      />
      {water.map(([start, end]) => (
        <rect
          key={start}
          x={xOf(start)}
          y={TOP}
          width={Math.max(3, xOf(end) - xOf(start))}
          height={PLOT_HEIGHT}
          fill="rgba(56, 189, 248, 0.14)"
        />
      ))}
      <polyline
        fill="none"
        stroke="rgba(238, 240, 244, 0.48)"
        strokeWidth={1.25}
        points={ground}
      />
      <polyline
        fill="none"
        stroke={color}
        strokeWidth={isMetro ? 2.4 : 2}
        points={pointsOf((s) => s.alignment_z_m)}
      />
      {samples.map((sample, i) => {
        const previous = samples[i - 1];
        if (!previous || sample.regime !== "Deep TBM") return null;
        return (
          <line
            key={i}
            x1={xOf(previous.dist_m)}
            y1={yOf(previous.alignment_z_m)}
            x2={xOf(sample.dist_m)}
            y2={yOf(sample.alignment_z_m)}
            stroke="#f59e0b"
            strokeWidth={3}
            strokeOpacity={0.55}
          />
        );
      })}

      {steepest.grade >= 0.5 && (
        <circle
          cx={xOf(steepest.dist)}
          cy={yOf(steepest.z)}
          r={4.2}
          fill="none"
          stroke={isTooSteep ? "#fb7185" : "#eef0f4"}
          strokeWidth={1.3}
          strokeDasharray="2 1.5"
        >
          <title>
            {`Steepest grade: ${profile.max_grade_pct.toFixed(1)}% at ${(steepest.dist / 1000).toFixed(2)} km`}
          </title>
        </circle>
      )}

      {stations.map((station, i) => {
        const x = xOf(station.dist_m);
        const y = yOf(station.alignment_z_m);
        const depth = isMetro ? ` (-${station.depth_m.toFixed(0)}m)` : "";
        return (
          <g key={i}>
            {isMetro && (
              <line
                x1={x}
                y1={yOf(station.surface_z_m)}
                x2={x}
                y2={y}
                stroke="rgba(238,240,244,0.34)"
                strokeWidth={1.2}
                strokeDasharray="2 2"
              />
            )}
            <circle cx={x} cy={y} r={3} fill="#eef0f4" stroke={color} strokeWidth={1.5} />
            {i % labelEvery === 0 && (
              <text
                x={x}
                y={HEIGHT - 5}
                textAnchor={x > WIDTH - 2 * LEFT ? "end" : "middle"}
                fill="#a5abb8"
                fontSize={9}
                fontFamily="var(--font-mono)"
              >
                {`${(station.dist_m / 1000).toFixed(1)}km${depth}`}
              </text>
            )}
          </g>
        );
      })}
    </svg>
  );
}
