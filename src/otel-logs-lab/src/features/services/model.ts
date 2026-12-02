// Services at a glance (design 3.11), free of React: the rows of the table from one timeline broken down by
// the service name, their volume over time folded into a few columns for a small chart, the order and the
// search of the table, and what the answer cannot attribute to a listed service.

import { BY_BUCKETS_MAX, type Bucket, type Condition, type Seconds, type TimelineAnswer, type Window } from '../../api/wire';
import { formatSeconds, STEPS, zoneLabel, type Zone } from '../../lib/time';

export { SERVICE_KEY } from '../../lib/row';

/** The errors column counts the records at level error or above, under the page's conditions. */
export const ERRORS: Condition[] = [{ key: 'level', op: 'gte', value: 'error' }];

/** Columns of a row's small chart. */
export const COLUMNS = 48;

export interface ServiceRow {
  /** `null`: records without a service name. */
  name: string | null;
  count: number;
  /** Of the matches (the sum of the buckets' counts), 0 to 1. */
  share: number;
  /** The service's records per column, oldest first. */
  columns: number[];
  /** Its records at level error or above; `null` before the errors count has a first part. */
  errors: number | null;
  /** Errors over its records, 0 to 1; `null` with no errors count or no records. */
  errorShare: number | null;
  /** Its errors per column, oldest first; empty with no errors count. */
  errorColumns: number[];
}

export interface ServicesModel {
  rows: ServiceRow[];
  /** The matches: the sum of the buckets' counts. */
  total: number;
  columns: number;
  /** Per column, the matches of every service: the scale of the expanded chart and of the hatching. */
  totals: number[];
  /**
   * Records in the total but under no listed service: the answer lists at most 200 values per bucket, so
   * these belong to services beyond them.
   */
  unlisted: number;
  /** Records of files in which the service name could not be counted. */
  uncounted: number;
  /** Some bucket's services add to more than its count: a record with several service names. */
  overlap: boolean;
  /** The errors of the matches: the sum of the errors timeline's counts; `null` without it. */
  errors: number | null;
}

/**
 * The timeline's step and origin for the services view: steps of an hour or less on the zone's whole steps
 * (as the chart asks), the smallest that gives at most `COLUMNS` buckets, else an hour, or whole hours past
 * 2,000 of them. A coarser timeline is folded into the columns in the page.
 */
export function servicesGrid(w: Window, offsetSeconds: number): { step: Seconds; origin: Seconds } {
  const span = Math.max(1, w.before - w.after);
  // Hours at most, and few enough buckets for a timeline by service (the plugin refuses more than 2,000).
  const step = STEPS.find((s) => span / s <= COLUMNS) ?? 3600 * Math.max(1, Math.ceil(span / 3600 / BY_BUCKETS_MAX));
  const origin = ((-offsetSeconds % step) + step) % step;
  return { step, origin };
}

/** The column of an instant: the window cut into `n` equal parts. */
export function columnOf(t: Seconds, w: Window, n: number): number {
  const span = Math.max(1, w.before - w.after);
  return Math.min(n - 1, Math.max(0, Math.floor(((t - w.after) * n) / span)));
}

export function columnsFor(w: Window, step: Seconds): number {
  return Math.max(1, Math.min(COLUMNS, Math.ceil((w.before - w.after) / step)));
}

const nameKey = (v: string | null) => (v === null ? '\u0000' : `=${v}`);

/** Per service, its errors and their columns, from the timeline by service under `ERRORS`. */
function errorsByName(errors: TimelineAnswer, w: Window, n: number): { byName: Map<string, { count: number; columns: number[] }>; total: number } {
  const byName = new Map<string, { count: number; columns: number[] }>();
  let total = 0;
  for (const b of errors.buckets) {
    total += b.count;
    const col = columnOf(b.start, w, n);
    for (const [value, count] of b.by ?? []) {
      const k = nameKey(value);
      let e = byName.get(k);
      if (!e) byName.set(k, (e = { count: 0, columns: new Array<number>(n).fill(0) }));
      e.count += count;
      e.columns[col]! += count;
    }
  }
  return { byName, total };
}

/**
 * The rows from the timeline by service; with `errors` (the same timeline under `ERRORS`), each row's errors
 * and error share. A service with no record in the errors count has 0 errors once that count has an answer.
 */
export function buildServices(timeline: TimelineAnswer | null, w: Window, errors: TimelineAnswer | null = null): ServicesModel {
  const n = timeline ? columnsFor(w, timeline.step) : 1;
  const byName = new Map<string, ServiceRow>();
  const totals = new Array<number>(n).fill(0);
  let total = 0;
  let unlisted = 0;
  let uncounted = 0;
  let overlap = false;
  for (const b of timeline?.buckets ?? []) {
    total += b.count;
    const col = columnOf(b.start, w, n);
    totals[col]! += b.count;
    let listed = 0;
    for (const [value, count] of b.by ?? []) {
      listed += count;
      const k = nameKey(value);
      let row = byName.get(k);
      if (!row) byName.set(k, (row = { name: value, count: 0, share: 0, columns: new Array<number>(n).fill(0), errors: null, errorShare: null, errorColumns: [] }));
      row.count += count;
      row.columns[col]! += count;
    }
    const notCounted = b.uncounted ?? 0;
    uncounted += notCounted;
    const rest = b.count - listed - notCounted;
    if (rest > 0) unlisted += rest;
    else if (rest < 0) overlap = true;
  }
  const rows = [...byName.values()];
  const errs = errors ? errorsByName(errors, w, n) : null;
  for (const r of rows) {
    r.share = total > 0 ? r.count / total : 0;
    if (!errs) continue;
    const e = errs.byName.get(nameKey(r.name));
    r.errors = e?.count ?? 0;
    r.errorColumns = e?.columns ?? new Array<number>(n).fill(0);
    r.errorShare = r.count > 0 ? Math.min(1, r.errors / r.count) : null;
  }
  return { rows: sortServices(rows, 'volume', 'desc'), total, columns: n, totals, unlisted, uncounted, overlap, errors: errs ? errs.total : null };
}

/** The orders of the services, kept in the address (`ss`). */
export type SortKey = 'volume' | 'name' | 'errors' | 'errorShare';
export type SortDir = 'asc' | 'desc';

/** "No service name" sorts after every name, whatever the direction, so that it is found in one place. */
function compareNames(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  const x = a.toLowerCase();
  const y = b.toLowerCase();
  return x < y ? -1 : x > y ? 1 : a < b ? -1 : 1;
}

export function sortServices(rows: readonly ServiceRow[], key: SortKey, dir: SortDir): ServiceRow[] {
  const sign = dir === 'asc' ? 1 : -1;
  // A row without a number yet sorts after the rows with one, whatever the direction.
  const byNumber = (x: number | null, y: number | null) => (x === null ? (y === null ? 0 : 1) : y === null ? -1 : sign * (x - y));
  return [...rows].sort((a, b) => {
    if (key === 'volume') return sign * (a.count - b.count) || compareNames(a.name, b.name);
    if (key === 'errors') return byNumber(a.errors, b.errors) || sign * (a.count - b.count) || compareNames(a.name, b.name);
    if (key === 'errorShare') return byNumber(a.errorShare, b.errorShare) || byNumber(a.errors, b.errors) || compareNames(a.name, b.name);
    if (a.name === null || b.name === null) return compareNames(a.name, b.name);
    return sign * compareNames(a.name, b.name);
  });
}

export const NO_NAME = 'no service name';

export function labelOf(name: string | null): string {
  return name ?? NO_NAME;
}

/** Case-insensitive substring of the name; "no service name" finds the row of records without one. */
export function filterServices(rows: readonly ServiceRow[], term: string): ServiceRow[] {
  const t = term.trim().toLowerCase();
  if (t === '') return [...rows];
  return rows.filter((r) => labelOf(r.name).toLowerCase().includes(t));
}

/**
 * The part of the window not counted yet, as columns: the parts cover the window from its newest end, so
 * the columns wholly before `covered.after` are not counted yet.
 */
export function uncountedColumns(w: Window, covered: Window | null, done: boolean, n: number): number {
  if (done) return 0;
  if (!covered) return n;
  const span = Math.max(1, w.before - w.after);
  return Math.max(0, Math.min(n, Math.floor(((covered.after - w.after) * n) / span)));
}

/** Per column and level, for the expanded chart; levels in the answer's order. */
export function levelColumns(timeline: TimelineAnswer | null, w: Window): { columns: number; series: Map<string, number[]>; totals: number[] } {
  const n = timeline ? columnsFor(w, timeline.step) : 1;
  const series = new Map<string, number[]>();
  const totals = new Array<number>(n).fill(0);
  for (const b of (timeline?.buckets ?? []) as Bucket[]) {
    const col = columnOf(b.start, w, n);
    totals[col]! += b.count;
    for (const [value, count] of b.by ?? []) {
      const k = value ?? 'none';
      let s = series.get(k);
      if (!s) series.set(k, (s = new Array<number>(n).fill(0)));
      s[col]! += count;
    }
  }
  return { columns: n, series, totals };
}

/** The ends of the small charts' time axis: times of day, with the date when the range spans days, the zone at the end. */
export function axisEnds(w: { after: number; before: number }, zone: Zone, compact = false): { start: string; end: string } {
  const date = w.before - w.after >= 86_400;
  // Compact (a column 144 px wide): minutes, and the month and day when the range spans days.
  const at = (s: number) => {
    const full = formatSeconds(s, zone, { date });
    return compact ? (date ? full.slice(5, 16) : full.slice(0, 5)) : full;
  };
  return { start: at(w.after), end: compact ? at(w.before) : `${at(w.before)} ${zoneLabel(zone, w.before * 1000)}` };
}
