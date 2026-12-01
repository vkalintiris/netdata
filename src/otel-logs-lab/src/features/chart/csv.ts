// The table of the chart's numbers (design 3.3) as rows of cells, and as CSV. The table view on the page
// and the download are made from the same rows, so they cannot disagree.

import type { Window } from '../../api/wire';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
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

export function tableRows(model: ChartModel, zone: Zone): TableRow[] {
  return model.bars.map((b) => {
    const known = b.coverage !== 'none';
    return {
      start: cellTime(b.start, zone),
      end: cellTime(b.end, zone),
      count: known ? b.count : null,
      values: b.values.map((v) => (known ? v : null)),
      partial: b.partial,
      counted: b.coverage === 'full' ? 'yes' : b.coverage === 'part' ? 'partly' : 'not yet',
      growing: b.growing,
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
  const s = typeof v === 'string' && /^[=+\-@\t\r]/.test(v) ? `'${v}` : String(v);
  return /[",\n\r]/.test(s) || s !== s.trim() ? `"${s.replace(/"/g, '""')}"` : s;
}

export function toCsv(model: ChartModel, zone: Zone): string {
  const header = tableHeader(model);
  const withSeries = header.length > 6;
  const lines = [header.map(cell).join(',')];
  for (const r of tableRows(model, zone)) {
    const row = [r.start, r.end, r.count, ...(withSeries ? r.values : []), r.partial ? 'yes' : 'no', r.counted, r.growing ? 'yes' : 'no'];
    lines.push(row.map(cell).join(','));
  }
  return `${lines.join('\r\n')}\r\n`;
}

export function csvFileName(w: Window, by: string | undefined): string {
  return `otel-logs-chart-${w.after}-${w.before}${by ? `-by-${by.replace(/[^A-Za-z0-9._-]+/g, '_')}` : ''}.csv`;
}
