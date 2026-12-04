import { ArrowDownToLine, Mountain, Waves, X } from "lucide-react";
import { useAppStore } from "../store/appStore";

export function CrossSectionPanel() {
  const profile = useAppStore((s) => s.selectedLineProfile);
  const selectLineForProfile = useAppStore((s) => s.selectLineForProfile);

  if (!profile || profile.samples.length < 2) return null;

  const isMetro = profile.mode === "Metro";
  const w = 680;
  const h = 148;
  const padL = 44;
  const padR = 18;
  const padT = 18;
  const padB = 26;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;

  const totalLen = Math.max(1, profile.total_length_m);

  let minZ = Infinity;
  let maxZ = -Infinity;
  for (const s of profile.samples) {
    minZ = Math.min(minZ, s.surface_z_m, s.alignment_z_m);
    maxZ = Math.max(maxZ, s.surface_z_m, s.alignment_z_m);
  }
  const zSpan = Math.max(18, maxZ - minZ);
  const zLo = minZ - zSpan * 0.14;
  const zHi = maxZ + zSpan * 0.16;

  const xOf = (distM: number) => padL + (distM / totalLen) * plotW;
  const yOf = (zM: number) => padT + ((zHi - zM) / (zHi - zLo)) * plotH;

  const surfacePts = profile.samples
    .map((s) => `${xOf(s.dist_m).toFixed(1)},${yOf(s.surface_z_m).toFixed(1)}`)
    .join(" ");

  const groundPoly = [
    `${xOf(0).toFixed(1)},${(padT + plotH).toFixed(1)}`,
    surfacePts,
    `${xOf(totalLen).toFixed(1)},${(padT + plotH).toFixed(1)}`,
  ].join(" ");

  const alignmentPts = profile.samples
    .map((s) => `${xOf(s.dist_m).toFixed(1)},${yOf(s.alignment_z_m).toFixed(1)}`)
    .join(" ");

  const lineRgb = `rgb(${profile.color[0]}, ${profile.color[1]}, ${profile.color[2]})`;

  // Collect contiguous water spans for cyan riverbed highlights
  const waterSpans: Array<[number, number]> = [];
  let wStart: number | null = null;
  for (const s of profile.samples) {
    if (s.under_water && wStart === null) {
      wStart = s.dist_m;
    } else if (!s.under_water && wStart !== null) {
      waterSpans.push([wStart, s.dist_m]);
      wStart = null;
    }
  }
  if (wStart !== null) {
    waterSpans.push([wStart, totalLen]);
  }

  return (
    <div className="pointer-events-auto mx-auto w-full max-w-3xl rounded-xl border border-zinc-800/90 bg-zinc-950/92 px-3.5 py-2.5 backdrop-blur-md shadow-2xl">
      <div className="mb-1.5 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2">
          <span
            className="h-2.5 w-2.5 rounded-full"
            style={{ backgroundColor: lineRgb }}
          />
          <span className="text-xs font-semibold text-zinc-100">
            {profile.name} — Longitudinal Engineering Profile
          </span>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
            {profile.mode}
          </span>
        </div>

        <div className="flex items-center gap-3 font-mono text-[10px] text-zinc-400">
          <span className="flex items-center gap-1">
            <Mountain className="h-3 w-3 text-emerald-400" />
            Max Grade{" "}
            <strong
              className={
                (isMetro && profile.max_grade_pct > 4.05) ||
                (profile.mode === "Tram" && profile.max_grade_pct > 7.5)
                  ? "text-rose-400"
                  : "text-zinc-200"
              }
            >
              {profile.max_grade_pct.toFixed(1)}%
            </strong>
          </span>
          {isMetro && (
            <>
              <span className="flex items-center gap-1">
                <ArrowDownToLine className="h-3 w-3 text-violet-400" />
                Max Depth{" "}
                <strong className="text-violet-300">
                  -{profile.max_depth_m.toFixed(0)}m
                </strong>
              </span>
              <span>
                C&amp;C{" "}
                <strong className="text-sky-300">
                  {(profile.cut_and_cover_m / 1000).toFixed(2)}km
                </strong>{" "}
                / TBM{" "}
                <strong className="text-amber-300">
                  {(profile.deep_tbm_m / 1000).toFixed(2)}km
                </strong>
              </span>
            </>
          )}
          {waterSpans.length > 0 && (
            <span className="flex items-center gap-1 text-cyan-300">
              <Waves className="h-3 w-3" />
              River Crossing
            </span>
          )}
          <button
            onClick={() => void selectLineForProfile(null)}
            className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-white"
            title="Close cross-section"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <svg viewBox={`0 0 ${w} ${h}`} className="w-full h-36 select-none">
        {/* Horizontal elevation gridlines */}
        {[0, 0.5, 1].map((frac) => {
          const z = zLo + (zHi - zLo) * (1 - frac);
          const y = padT + frac * plotH;
          return (
            <g key={frac}>
              <line
                x1={padL}
                y1={y}
                x2={w - padR}
                y2={y}
                stroke="rgba(113,113,122,0.22)"
                strokeDasharray="3 3"
              />
              <text
                x={padL - 5}
                y={y + 3}
                textAnchor="end"
                fill="#71717a"
                fontSize={9}
                fontFamily="monospace"
              >
                {z.toFixed(0)}m
              </text>
            </g>
          );
        })}

        {/* Subsurface earth fill */}
        <polygon points={groundPoly} fill="rgba(39, 39, 42, 0.55)" />

        {/* Water crossing overlays */}
        {waterSpans.map(([d0, d1], i) => (
          <rect
            key={i}
            x={xOf(d0)}
            y={padT}
            width={Math.max(3, xOf(d1) - xOf(d0))}
            height={plotH}
            fill="rgba(6, 182, 212, 0.14)"
          />
        ))}

        {/* DEM Terrain Surface */}
        <polyline
          fill="none"
          stroke="#34d399"
          strokeWidth={1.6}
          points={surfacePts}
        />

        {/* Alignment Curve (underground tunnel or surface track) */}
        <polyline
          fill="none"
          stroke={lineRgb}
          strokeWidth={isMetro ? 2.6 : 2.2}
          points={alignmentPts}
        />

        {/* Deep TBM segments highlighted in subtle amber overlay */}
        {isMetro &&
          profile.samples.slice(1).map((s, idx) => {
            const prev = profile.samples[idx];
            if (s.regime !== "Deep TBM") return null;
            return (
              <line
                key={idx}
                x1={xOf(prev.dist_m)}
                y1={yOf(prev.alignment_z_m)}
                x2={xOf(s.dist_m)}
                y2={yOf(s.alignment_z_m)}
                stroke="#f59e0b"
                strokeWidth={3.2}
                strokeOpacity={0.65}
              />
            );
          })}

        {/* Vertical station shafts + depth labels */}
        {profile.stations.map((st, idx) => {
          const sx = xOf(st.dist_m);
          const sySurf = yOf(st.surface_z_m);
          const syPlat = yOf(st.alignment_z_m);
          return (
            <g key={idx}>
              {isMetro && (
                <line
                  x1={sx}
                  y1={sySurf}
                  x2={sx}
                  y2={syPlat}
                  stroke="#a78bfa"
                  strokeWidth={1.5}
                  strokeDasharray="2 2"
                />
              )}
              <circle
                cx={sx}
                cy={syPlat}
                r={3.5}
                fill="#fafafa"
                stroke={lineRgb}
                strokeWidth={1.6}
              />
              {idx % Math.max(1, Math.ceil(profile.stations.length / 8)) === 0 && (
                <text
                  x={sx}
                  y={h - 6}
                  textAnchor="middle"
                  fill="#a1a1aa"
                  fontSize={8.5}
                  fontFamily="monospace"
                >
                  {(st.dist_m / 1000).toFixed(1)}km
                  {isMetro ? ` (-${st.depth_m.toFixed(0)}m)` : ""}
                </text>
              )}
            </g>
          );
        })}
      </svg>
    </div>
  );
}
