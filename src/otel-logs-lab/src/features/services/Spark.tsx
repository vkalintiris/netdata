// A row's volume over time as inline SVG: two paths of bars (its errors at the foot of each column, the rest
// above them), cheap enough for hundreds of rows (no chart library instance per row). The columns not
// counted yet are shaded and named in the title.

import { memo } from 'react';

export const SPARK_W = 144;
export const SPARK_H = 20;

/** Bars of `values` standing on `base` (per column, in records); both scaled to `peak`. */
function barsPath(values: readonly number[], base: readonly number[] | null, peak: number, w: number, h: number): string {
  if (peak <= 0) return '';
  const cw = w / values.length;
  let d = '';
  for (let i = 0; i < values.length; i++) {
    const v = values[i]!;
    if (v <= 0) continue;
    const y0 = h - ((base?.[i] ?? 0) / peak) * h;
    // At least one pixel, so that a column with a few records is not drawn as empty.
    const bh = Math.max(1, (v / peak) * h);
    d += `M${(i * cw).toFixed(2)} ${(y0 - bh).toFixed(2)}h${Math.max(0.5, cw - 0.5).toFixed(2)}V${y0.toFixed(2)}H${(i * cw).toFixed(2)}Z`;
  }
  return d;
}

export const Spark = memo(function Spark({
  values,
  errors,
  notCounted,
  label,
  color = 'currentColor',
}: {
  values: readonly number[];
  /** The errors among `values`, per column; empty when not counted. */
  errors?: readonly number[];
  /** Columns, from the oldest, not counted yet. */
  notCounted: number;
  label: string;
  color?: string;
}) {
  let peak = 0;
  for (const v of values) if (v > peak) peak = v;
  const cw = SPARK_W / Math.max(1, values.length);
  const errs = errors && errors.length === values.length ? errors : null;
  // The rest stands on the errors; an errors count ahead of the records count never draws below zero.
  const base = errs ? values.map((v, i) => Math.min(v, errs[i]!)) : null;
  const rest = base ? values.map((v, i) => v - base[i]!) : values;
  return (
    <svg width={SPARK_W} height={SPARK_H} viewBox={`0 0 ${SPARK_W} ${SPARK_H}`} role="img" aria-label={label} className="block shrink-0 text-accent">
      <title>{label}</title>
      {notCounted > 0 ? <rect x={0} y={0} width={notCounted * cw} height={SPARK_H} className="fill-line" opacity={0.6} /> : null}
      <path d={barsPath(rest, base, peak, SPARK_W, SPARK_H)} fill={color} />
      {base ? <path d={barsPath(base, null, peak, SPARK_W, SPARK_H)} className="fill-red-600 dark:fill-red-400" data-testid="spark-errors" /> : null}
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
