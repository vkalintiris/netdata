// A row's volume over time as inline SVG: one path of bars, cheap enough for hundreds of rows (no chart
// library instance per row). The columns not counted yet are shaded and named in the title.

import { memo } from 'react';

export const SPARK_W = 144;
export const SPARK_H = 20;

function barsPath(values: readonly number[], peak: number, w: number, h: number): string {
  if (peak <= 0) return '';
  const cw = w / values.length;
  let d = '';
  for (let i = 0; i < values.length; i++) {
    const v = values[i]!;
    if (v <= 0) continue;
    // At least one pixel, so that a column with a few records is not drawn as empty.
    const bh = Math.max(1, (v / peak) * h);
    d += `M${(i * cw).toFixed(2)} ${(h - bh).toFixed(2)}h${Math.max(0.5, cw - 0.5).toFixed(2)}V${h}H${(i * cw).toFixed(2)}Z`;
  }
  return d;
}

export const Spark = memo(function Spark({
  values,
  notCounted,
  label,
  color = 'currentColor',
}: {
  values: readonly number[];
  /** Columns, from the oldest, not counted yet. */
  notCounted: number;
  label: string;
  color?: string;
}) {
  let peak = 0;
  for (const v of values) if (v > peak) peak = v;
  const cw = SPARK_W / Math.max(1, values.length);
  return (
    <svg width={SPARK_W} height={SPARK_H} viewBox={`0 0 ${SPARK_W} ${SPARK_H}`} role="img" aria-label={label} className="block shrink-0 text-accent">
      <title>{label}</title>
      {notCounted > 0 ? <rect x={0} y={0} width={notCounted * cw} height={SPARK_H} className="fill-line" opacity={0.6} /> : null}
      <path d={barsPath(values, peak, SPARK_W, SPARK_H)} fill={color} />
      <line x1={0} x2={SPARK_W} y1={SPARK_H - 0.5} y2={SPARK_H - 0.5} className="stroke-line" strokeWidth={1} />
    </svg>
  );
});

/** Stacked bars per level for the expanded chart; colours come with the legend's letters and names. */
export function StackedBars({
  series,
  totals,
  notCounted,
  width,
  height,
  label,
}: {
  series: { color: string; values: readonly number[] }[];
  totals: readonly number[];
  notCounted: number;
  width: number;
  height: number;
  label: string;
}) {
  let peak = 0;
  for (const v of totals) if (v > peak) peak = v;
  const n = Math.max(1, totals.length);
  const cw = width / n;
  const base = new Array<number>(n).fill(0);
  const paths: { color: string; d: string }[] = [];
  for (const s of series) {
    let d = '';
    for (let i = 0; i < n; i++) {
      const v = s.values[i] ?? 0;
      if (v <= 0 || peak <= 0) continue;
      const y0 = height - (base[i]! / peak) * height;
      const bh = (v / peak) * height;
      base[i]! += v;
      d += `M${(i * cw).toFixed(2)} ${(y0 - bh).toFixed(2)}h${Math.max(0.5, cw - 1).toFixed(2)}V${y0.toFixed(2)}H${(i * cw).toFixed(2)}Z`;
    }
    paths.push({ color: s.color, d });
  }
  return (
    <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} role="img" aria-label={label} className="block">
      <title>{label}</title>
      {notCounted > 0 ? <rect x={0} y={0} width={notCounted * cw} height={height} className="fill-line" opacity={0.6} /> : null}
      {paths.map((p, i) => (
        <path key={i} d={p.d} fill={p.color} />
      ))}
      <line x1={0} x2={width} y1={height - 0.5} y2={height - 0.5} className="stroke-line" strokeWidth={1} />
    </svg>
  );
}
