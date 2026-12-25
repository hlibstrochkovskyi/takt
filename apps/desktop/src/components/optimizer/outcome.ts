import type { EconomicsSummary, ParetoAlternativeDto } from "../../ipc/types";

/** What a proposal achieves. */
export interface Outcome {
  transitShare: number;
  timeChangeMin: number;
  economics: EconomicsSummary;
}

/** As estimated by the search. `usualTimeMin` is the average trip without transit. */
export function estimateOf(alternative: ParetoAlternativeDto, usualTimeMin: number): Outcome {
  const { fast_metrics: metrics, economics } = alternative;
  return {
    transitShare: metrics.transit_share_pct,
    timeChangeMin: metrics.avg_travel_time_min - usualTimeMin,
    economics,
  };
}

/** From the simulated day if there is one, otherwise as estimated. */
export function outcomeOf(alternative: ParetoAlternativeDto, usualTimeMin: number): Outcome {
  const { simulated } = alternative;
  if (!simulated) return estimateOf(alternative, usualTimeMin);
  return {
    transitShare: simulated.transit_share_pct,
    timeChangeMin: simulated.avg_time_change_min,
    economics: simulated.economics,
  };
}

/** A change such as "+0.25" or "−1.30". Without a sign if it rounds to zero. */
export function signed(value: number, digits: number): string {
  const text = Math.abs(value).toFixed(digits);
  if (Number(text) === 0) return text;
  return `${value < 0 ? "−" : "+"}${text}`;
}
