// The table of the chart's numbers (design 3.3) as rows of cells, and as CSV. The table view on the page
// and the download are made from the same rows, so they cannot disagree.

import type { Window } from '../../api/wire';
import { guardFormula } from '../../lib/csv';
import { formatSeconds, offsetSeconds, zoneLabel, type Zone } from '../../lib/time';
import { clockEdges, type Edge } from './grid';
import type { ChartModel } from './model';

export interface TableRow {
  start: string;
  end: string;
  /** `null` when the bar is not counted yet. */
  count: number | null;
  values: (number | null)[];
  partial: boolean;
  counted: 'yes' | 'partly' | 'not yet';
  growing: boolean;
}

/** A time with its zone's offset at that instant, so that rows across a daylight-saving change stay exact. */
export function cellTime(s: number, zone: Zone): string {
  return `${formatSeconds(s, zone)} ${zoneLabel(zone, s * 1000)}`;
}

/** The rows of the table: the chart's bars as charted, or their sums per hour or per day of the zone. */
export type TableSize = 'bars' | 'hour' | 'day';

/** A row of the table: a span of time and the bars it adds up (indexes into `model.bars`, oldest first). */
export interface TableSpan extends Edge {
  bars: number[];
}

/**
 * The bars added up per hour or per day of the zone (a day of 23 or 25 hours on a clock change is one row),
 * or `null` when the size does not fit: a bar crosses an hour or a day, or no row would add up two bars.
 */
export function tableSpans(model: ChartModel, zone: Zone, size: TableSize): TableSpan[] | null {
  const bars = model.bars;
  if (size === 'bars') return bars.map((b, i) => ({ start: b.start, end: b.end, partial: b.partial, bars: [i] }));
  if (bars.length === 0) return null;
  const extent = { after: bars[0]!.start, before: bars[bars.length - 1]!.end };
  const periods = size === 'hour' ? hourEdges(extent, zone) : clockEdges(extent, 24, zone);
  const out: TableSpan[] = [];
  let p = 0;
  let joins = false;
  for (let i = 0; i < bars.length; i++) {
    const b = bars[i]!;
    while (p < periods.length && periods[p]!.end <= b.start) p++;
    const period = periods[p];
    if (!period || b.start < period.start || b.end > period.end) return null;
    const last = out[out.length - 1];
    if (last && last.start === period.start) {
      last.bars.push(i);
      joins = true;
    } else out.push({ start: period.start, end: period.end, partial: period.partial, bars: [i] });
  }
  return joins ? out : null;
}

/**
 * The hours of the zone's clock over a window, clipped to it. Real hours: the hour a clock shows twice when
 * it goes back is two rows, as it is two hours of records.
 */
function hourEdges(w: Window, zone: Zone): Edge[] {
  const off = offsetSeconds(zone, w.after * 1000);
  const out: Edge[] = [];
  for (let s = Math.floor((w.after + off) / 3600) * 3600 - off; s < w.before; s += 3600) {
    const e = s + 3600;
    out.push({ start: Math.max(s, w.after), end: Math.min(e, w.before), partial: s < w.after || e > w.before });
  }
  return out;
}

/** The sizes the table offers for these bars: as charted always, then those that fit. */
export function tableSizes(model: ChartModel, zone: Zone): TableSize[] {
  const out: TableSize[] = ['bars'];
  for (const size of ['hour', 'day'] as const) if (tableSpans(model, zone, size)) out.push(size);
  return out;
}

/** "per 10 min", from the bars' length (a whole bar, not one clipped by the window). */
export function barSizeWords(model: ChartModel): string {
  const whole = model.bars.find((b) => !b.partial) ?? model.bars[0];
  const s = whole ? whole.end - whole.start : 0;
  if (s >= 82_800) return 'per day';
  if (s >= 3600 && s % 3600 === 0) return s === 3600 ? 'per hour' : `per ${s / 3600} hours`;
  if (s >= 60 && s % 60 === 0) return s === 60 ? 'per minute' : `per ${s / 60} min`;
  return s === 1 ? 'per second' : `per ${s} s`;
}

export function tableRows(model: ChartModel, zone: Zone, size: TableSize = 'bars'): (TableRow & { span: TableSpan })[] {
  const spans = tableSpans(model, zone, size) ?? tableSpans(model, zone, 'bars')!;
  return spans.map((span) => {
    let count: number | null = null;
    const values: (number | null)[] = model.series.map(() => null);
    let full = 0;
    let none = 0;
    let growing = false;
    for (const i of span.bars) {
      const b = model.bars[i]!;
      growing ||= b.growing;
      if (b.coverage === 'none') {
        none++;
        continue;
      }
      if (b.coverage === 'full') full++;
      count = (count ?? 0) + b.count;
      for (let j = 0; j < values.length; j++) values[j] = (values[j] ?? 0) + (b.values[j] ?? 0);
    }
    const n = span.bars.length;
    return {
      start: cellTime(span.start, zone),
      end: cellTime(span.end, zone),
      count,
      values,
      partial: span.partial,
      counted: full === n ? 'yes' : none === n ? 'not yet' : 'partly',
      growing,
      span,
    };
  });
}

export function tableHeader(model: ChartModel): string[] {
  const series = model.series.length === 1 && model.series[0]!.kind === 'all' ? [] : model.series.map((s) => s.name);
  return ['start', 'end', 'count', ...series, 'partial', 'counted', 'may still grow'];
}

function cell(v: string | number | null): string {
  if (v === null) return '';
  // A series name is a field's value: one that starts like a formula is not run by a spreadsheet.
  const s = typeof v === 'string' ? guardFormula(v) : String(v);
  return /[",\n\r]/.test(s) || s !== s.trim() ? `"${s.replace(/"/g, '""')}"` : s;
}

export function toCsv(model: ChartModel, zone: Zone, size: TableSize = 'bars'): string {
  const header = tableHeader(model);
  const withSeries = header.length > 6;
  const lines = [header.map(cell).join(',')];
  for (const r of tableRows(model, zone, size)) {
    const row = [r.start, r.end, r.count, ...(withSeries ? r.values : []), r.partial ? 'yes' : 'no', r.counted, r.growing ? 'yes' : 'no'];
    lines.push(row.map(cell).join(','));
  }
  return `${lines.join('\r\n')}\r\n`;
}

/** A time in a file name: UTC, readable, without the colons some systems refuse ("2026-10-27T22-00-00Z"). */
function fileTime(s: number): string {
  return new Date(s * 1000).toISOString().slice(0, 19).replace(/:/g, '-') + 'Z';
}

export function csvFileName(w: Window, by: string | undefined, size: TableSize = 'bars'): string {
  const per = size === 'bars' ? '' : `-per-${size}`;
  return `otel-logs-chart-${fileTime(w.after)}-to-${fileTime(w.before)}${by ? `-by-${by.replace(/[^A-Za-z0-9._-]+/g, '_')}` : ''}${per}.csv`;
}
