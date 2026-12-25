import { useState } from "react";
import type { ParetoAlternativeDto } from "../../ipc/types";
import { formatUsdM } from "../../utils/format";
import { SegmentedControl } from "../ui";
import { outcomeOf, signed } from "./outcome";

const WIDTH = 272;
const HEIGHT = 112;
const LEFT = 36;
const RIGHT = 12;
const TOP = 14;
const BOTTOM = 20;
const PLOT_WIDTH = WIDTH - LEFT - RIGHT;
const PLOT_HEIGHT = HEIGHT - TOP - BOTTOM;
const FLOOR = TOP + PLOT_HEIGHT;

/** From this range of costs on, in millions, the axis is logarithmic. */
const WIDE_RANGE = 300;

type CostKind = "capex" | "npv";

interface Point {
  id: number;
  label: string;
  cost: number;
  share: number;
  text: string;
}

function pointOf(
  alternative: ParetoAlternativeDto,
  usualTimeMin: number,
  kind: CostKind,
): Point {
  const { transitShare, timeChangeMin, economics } = outcomeOf(alternative, usualTimeMin);
  const { capex_total_m: capex, npv_net_cost_m: npv } = economics;
  return {
    id: alternative.id,
    label: alternative.label,
    cost: kind === "capex" ? Math.max(0, capex) : npv,
    share: transitShare,
    text: [
      alternative.label,
      `${alternative.line_count}L`,
      `CAPEX ${formatUsdM(capex, 0)}`,
      `Net ${formatUsdM(npv, 0)}`,
      `PT ${transitShare.toFixed(1)}%`,
      `${signed(timeChangeMin, 2)} min per trip`,
    ].join(" · "),
  };
}

/** The proposals that no cheaper one beats in ridership. */
function frontOf(points: Point[]): Point[] {
  let best = -Infinity;
  return [...points]
    .sort((a, b) => a.cost - b.cost)
    .filter(({ share }) => {
      const isBetter = share > best;
      best = Math.max(best, share);
      return isBetter;
    });
}

/** Position of a cost on the horizontal axis. */
function costScale(low: number, high: number): (cost: number) => number {
  // With costs from a few buses to a metro, a logarithmic axis keeps the cheap ones apart.
  const isWide = high - low > WIDE_RANGE;
  const bend = (v: number) => (isWide ? Math.sign(v) * Math.log1p(Math.abs(v) / 45) : v);
  const start = bend(low);
  const range = Math.max(1e-3, bend(high) - start);
  return (cost) => LEFT + ((bend(cost) - start) / range) * PLOT_WIDTH;
}

/** Cost and transit share of the proposals. A click on one of them applies it. */
export function ParetoChart({
  alternatives,
  usualTimeMin,
  appliedId,
  onSelect,
}: {
  alternatives: ParetoAlternativeDto[];
  usualTimeMin: number;
  appliedId: number | null;
  onSelect: (id: number) => void;
}) {
  const [kind, setKind] = useState<CostKind>("capex");
  const points = alternatives.map((a) => pointOf(a, usualTimeMin, kind));
  const costs = points.map((p) => p.cost);
  const shares = points.map((p) => p.share);

  const lowCost = Math.min(...costs);
  const highCost = Math.max(lowCost + 20, ...costs);
  const lowShare = Math.max(0, Math.min(...shares) - 2);
  const highShare = Math.max(lowShare + 5, Math.max(...shares) + 2);
  const xOf = costScale(lowCost, highCost);
  const yOf = (share: number) =>
    TOP + ((highShare - share) / (highShare - lowShare)) * PLOT_HEIGHT;

  const front = frontOf(points);
  const showsBreakEven = kind === "npv" && lowCost < 0 && highCost > 0;

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between">
        <span className="text-[11px] text-[var(--takt-text-2)]">
          {kind === "capex" ? "CAPEX" : "Net NPV"} vs Transit Share
        </span>
        <div className="w-24">
          <SegmentedControl
            size="xs"
            ariaLabel="Pareto X axis"
            value={kind}
            onChange={setKind}
            options={[
              { value: "capex", label: "CAPEX" },
              { value: "npv", label: "NPV" },
            ]}
          />
        </div>
      </div>

      <svg
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        className="h-28 w-full select-none rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]"
      >
        <path
          d={`M${LEFT} ${TOP + PLOT_HEIGHT / 2}H${WIDTH - RIGHT}`}
          stroke="rgba(255,255,255,0.06)"
          strokeDasharray="2 3"
        />
        <path
          d={`M${LEFT} ${TOP}V${FLOOR}H${WIDTH - RIGHT}`}
          fill="none"
          stroke="rgba(255,255,255,0.14)"
        />
        {showsBreakEven && (
          <path
            d={`M${xOf(0)} ${TOP}V${FLOOR}`}
            stroke="rgba(74,222,128,0.45)"
            strokeDasharray="2 2"
          />
        )}
        {front.length >= 2 && (
          <polyline
            fill="none"
            stroke="rgba(238,240,244,0.32)"
            strokeWidth={1.25}
            strokeDasharray="3 2"
            points={front
              .map((p) => `${xOf(p.cost).toFixed(1)},${yOf(p.share).toFixed(1)}`)
              .join(" ")}
          />
        )}
        {points.map((p) => (
          <ProposalDot
            key={p.id}
            point={p}
            x={xOf(p.cost)}
            y={yOf(p.share)}
            isApplied={p.id === appliedId}
            onSelect={() => onSelect(p.id)}
          />
        ))}
        <g fill="#808796" fontSize={9} fontFamily="var(--font-mono)">
          <text x={LEFT} y={HEIGHT - 5}>
            {formatUsdM(lowCost, 0)}
          </text>
          <text x={WIDTH - RIGHT} y={HEIGHT - 5} textAnchor="end">
            {formatUsdM(highCost, 0)}
          </text>
          <text x={LEFT - 5} y={TOP + 4} textAnchor="end">
            {highShare.toFixed(0)}%
          </text>
          <text x={LEFT - 5} y={FLOOR} textAnchor="end">
            {lowShare.toFixed(0)}%
          </text>
        </g>
      </svg>
    </div>
  );
}

function ProposalDot({
  point,
  x,
  y,
  isApplied,
  onSelect,
}: {
  point: Point;
  x: number;
  y: number;
  isApplied: boolean;
  onSelect: () => void;
}) {
  return (
    <g
      role="button"
      tabIndex={0}
      aria-label={`Apply option #${point.id} ${point.label}`}
      onClick={onSelect}
      onKeyDown={(e) => {
        if (e.key !== "Enter" && e.key !== " ") return;
        e.preventDefault();
        onSelect();
      }}
      className="cursor-pointer focus:outline-none"
    >
      <title>{point.text}</title>
      <circle
        cx={x}
        cy={y}
        r={isApplied ? 5.5 : 4.2}
        fill={isApplied ? "#eef0f4" : "#808796"}
        stroke="#0b0c0e"
        strokeWidth={1.5}
      />
      <text
        x={x}
        y={y - 8}
        textAnchor="middle"
        fill={isApplied ? "#eef0f4" : "#a5abb8"}
        fontSize={9}
        fontFamily="var(--font-mono)"
      >
        #{point.id}
      </text>
    </g>
  );
}
