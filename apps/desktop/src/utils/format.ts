/** Millions of dollars, or billions from a thousand millions. */
export function formatUsdM(millions: number, decimals = 1, showPlus = false): string {
  const amount = Math.abs(millions);
  const sign = millions < -1e-6 ? "-" : showPlus && millions > 1e-6 ? "+" : "";
  if (amount >= 1000) return `${sign}$${(amount / 1000).toFixed(2)}B`;
  return `${sign}$${amount.toFixed(decimals)}M`;
}

export function withSign(value: number, decimals: number): string {
  return `${value >= 0 ? "+" : ""}${value.toFixed(decimals)}`;
}

/** Time of day such as "08:05". */
export function formatClock(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(Math.floor(minutes / 60) % 24)}:${pad(minutes % 60)}`;
}
