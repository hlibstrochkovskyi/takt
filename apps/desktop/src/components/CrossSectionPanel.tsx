import { X } from "lucide-react";
import { useAppStore } from "../store/appStore";

export function CrossSectionPanel() {
  const profile = useAppStore((s) => s.selectedLineProfile);
  const selectLineForProfile = useAppStore((s) => s.selectLineForProfile);

  if (!profile || profile.samples.length < 2) return null;

  const isMetro = profile.mode === "Metro";
  const w = 680;
  const h = 136;
  const padL = 42;
  const padR = 16;
  const padT = 14;
  const padB = 22;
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

  const gradeExceeded =
    (isMetro && profile.max_grade_pct > 4.05) ||
    (profile.mode === "Tram" && profile.max_grade_pct > 7.5);

  return (
    <div className="takt-panel pointer-events-auto mx-auto w-full max-w-[680px] rounded-[8px] px-3.5 py-2.5">
      <div className="mb-1.5 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0">
          <span
            className="h-2 w-2 shrink-0 rounded-full"
            style={{ backgroundColor: lineRgb }}
          />
          <span className="truncate text-[12px] font-medium text-[#eceef2]">
            {profile.name}
          </span>
          <span className="rounded-[4px] bg-white/[0.06] px-1.5 py-0.5 font-mono text-[10px] text-[#9499a6]">
            {profile.mode}
          </span>
          <span className="text-[11px] text-[#5e636e]">Elevation Profile</span>
        </div>

        <div className="flex items-center gap-3 font-mono text-[10px] text-[#7a808d] tabular-nums shrink-0">
          <span>
            Grade{" "}
            <strong className={gradeExceeded ? "text-rose-400" : "text-[#eceef2]"}>
              {profile.max_grade_pct.toFixed(1)}%
            </strong>
          </span>
          {isMetro && (
            <>
              <span>
                Depth <strong className="text-[#eceef2]">-{profile.max_depth_m.toFixed(0)}m</strong>
              </span>
              <span>
                C&amp;C <strong className="text-[#c7cbd4]">{(profile.cut_and_cover_m / 1000).toFixed(2)}km</strong>
                {" / "}TBM <strong className="text-[#c7cbd4]">{(profile.deep_tbm_m / 1000).toFixed(2)}km</strong>
              </span>
            </>
          )}
          {waterSpans.length > 0 && <span className="text-sky-300/90">River</span>}
          <button
            type="button"
            onClick={() => void selectLineForProfile(null)}
            className="takt-btn-ghost rounded p-0.5"
            title="Close profile"
          >
            <X className="h-3.5 w-3.5" strokeWidth={1.5} />
          </button>
        </div>
      </div>

      <svg viewBox={`0 0 ${w} ${h}`} className="h-32 w-full select-none">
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
                stroke="rgba(255,255,255,0.06)"
                strokeDasharray="2 3"
              />
              <text
                x={padL - 6}
                y={y + 3}
                textAnchor="end"
                fill="#5e636e"
                fontSize={9}
                fontFamily="monospace"
              >
                {z.toFixed(0)}m
              </text>
            </g>
          );
        })}

        <polygon points={groundPoly} fill="rgba(255, 255, 255, 0.035)" />

        {waterSpans.map(([d0, d1], i) => (
          <rect
            key={i}
            x={xOf(d0)}
            y={padT}
            width={Math.max(3, xOf(d1) - xOf(d0))}
            height={plotH}
            fill="rgba(56, 189, 248, 0.12)"
          />
        ))}

        {/* DEM Terrain Surface */}
        <polyline
          fill="none"
          stroke="rgba(236, 238, 242, 0.45)"
          strokeWidth={1.25}
          points={surfacePts}
        />

        {/* Alignment Curve */}
        <polyline
          fill="none"
          stroke={lineRgb}
          strokeWidth={isMetro ? 2.4 : 2.0}
          points={alignmentPts}
        />

        {/* Deep TBM segments */}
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
                strokeWidth={3}
                strokeOpacity={0.5}
              />
            );
          })}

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
                  stroke="rgba(236,238,242,0.3)"
                  strokeWidth={1.2}
                  strokeDasharray="2 2"
                />
              )}
              <circle
                cx={sx}
                cy={syPlat}
                r={3}
                fill="#eceef2"
                stroke={lineRgb}
                strokeWidth={1.5}
              />
              {idx % Math.max(1, Math.ceil(profile.stations.length / 8)) === 0 && (
                <text
                  x={sx}
                  y={h - 5}
                  textAnchor="middle"
                  fill="#6d7380"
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
