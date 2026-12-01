// Times on the page (design 3.1, 4): nanoseconds as BigInt, zones through `Intl`, no library.
// The zone of display is the browser's local zone or UTC, and is shown wherever a time is.

import { nanosToMillis, sameMillisecond, subMillisNanos, type Seconds } from '../api/wire';

export type Zone = 'local' | 'utc';

/** The IANA name `Intl` takes; `undefined` is the browser's zone. */
function tz(zone: Zone): string | undefined {
  return zone === 'utc' ? 'UTC' : undefined;
}

const partsFormats = new Map<string, Intl.DateTimeFormat>();

function partsFormat(zone: Zone): Intl.DateTimeFormat {
  const k = zone;
  let f = partsFormats.get(k);
  if (!f) {
    f = new Intl.DateTimeFormat('en-US', {
      timeZone: tz(zone),
      hourCycle: 'h23',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
    partsFormats.set(k, f);
  }
  return f;
}

export interface CivilTime {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
}

/** The wall-clock reading of an instant in a zone. */
export function civil(ms: number, zone: Zone): CivilTime {
  const p: Record<string, number> = {};
  for (const part of partsFormat(zone).formatToParts(new Date(ms))) if (part.type !== 'literal') p[part.type] = Number(part.value);
  return { year: p.year!, month: p.month!, day: p.day!, hour: p.hour! % 24, minute: p.minute!, second: p.second! };
}

/** Seconds the zone is ahead of UTC at an instant (daylight saving included). */
export function offsetSeconds(zone: Zone, ms: number): number {
  if (zone === 'utc') return 0;
  const c = civil(ms, zone);
  const asUtc = Date.UTC(c.year, c.month - 1, c.day, c.hour, c.minute, c.second);
  return Math.round((asUtc - Math.floor(ms / 1000) * 1000) / 1000);
}

/** "UTC", or the local zone's offset such as "UTC+02:00", at an instant. */
export function zoneLabel(zone: Zone, ms: number): string {
  if (zone === 'utc') return 'UTC';
  const off = offsetSeconds(zone, ms);
  const sign = off < 0 ? '-' : '+';
  const a = Math.abs(off);
  return `UTC${sign}${String(Math.floor(a / 3600)).padStart(2, '0')}:${String(Math.floor((a % 3600) / 60)).padStart(2, '0')}`;
}

const pad = (n: number, w = 2) => String(n).padStart(w, '0');

export interface FormatOptions {
  /** Show the date before the time (default true). */
  date?: boolean;
  /** `ns` shows all nine digits after the second; `ms` three; `s` none. */
  precision?: 's' | 'ms' | 'ns';
}

/** "2026-12-01 14:03:10.123" or with nanoseconds "…10.123456789"; the zone is shown apart. */
export function formatNanos(ns: bigint, zone: Zone, opts: FormatOptions = {}): string {
  const ms = nanosToMillis(ns);
  const c = civil(ms, zone);
  const date = opts.date === false ? '' : `${c.year}-${pad(c.month)}-${pad(c.day)} `;
  const base = `${date}${pad(c.hour)}:${pad(c.minute)}:${pad(c.second)}`;
  const precision = opts.precision ?? 'ms';
  if (precision === 's') return base;
  const milli = ((ms % 1000) + 1000) % 1000;
  if (precision === 'ms') return `${base}.${pad(milli, 3)}`;
  return `${base}.${pad(milli, 3)}${pad(subMillisNanos(ns), 6)}`;
}

export function formatSeconds(s: Seconds, zone: Zone, opts: FormatOptions = {}): string {
  return formatNanos(BigInt(s) * 1_000_000_000n, zone, { precision: 's', ...opts });
}

/** Nanoseconds are shown when a neighbouring row shares the millisecond (3.1). */
export function precisionAmong(prev: bigint | undefined, cur: bigint, next: bigint | undefined): 'ms' | 'ns' {
  return (prev !== undefined && sameMillisecond(prev, cur)) || (next !== undefined && sameMillisecond(next, cur)) ? 'ns' : 'ms';
}

// ---------------------------------------------------------------------------
// Chart buckets in the zone of display

/** Steps of an hour or less; longer ranges are drawn by day, added up in the page. */
export const STEPS: readonly Seconds[] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600];

export interface Grid {
  step: Seconds;
  origin: Seconds;
  /** Draw by calendar day: the page adds the hours of each day itself. */
  byDay: boolean;
}

/**
 * The step and origin to ask for a window drawn in at most `maxBuckets` bars. The origin puts bucket
 * edges on the zone's whole steps (it matters for zones with half-hour offsets).
 */
export function gridFor(w: { after: Seconds; before: Seconds }, maxBuckets: number, zone: Zone): Grid {
  const span = Math.max(1, w.before - w.after);
  const step = STEPS.find((s) => span / s <= maxBuckets) ?? 3600;
  const byDay = span / 3600 > maxBuckets;
  const off = offsetSeconds(zone, w.before * 1000);
  const origin = ((-off % step) + step) % step;
  return { step, origin, byDay };
}

/** The UTC instant (seconds) of the local midnight starting the given civil day. */
function midnight(year: number, month: number, day: number, zone: Zone): Seconds {
  const guess = Date.UTC(year, month - 1, day) / 1000;
  let t = guess - offsetSeconds(zone, guess * 1000);
  // A second pass settles the offset when the guess fell on the other side of a change.
  t = guess - offsetSeconds(zone, t * 1000);
  return t;
}

/** The calendar days of the zone that a window touches, each clipped to the window. */
export function calendarDays(w: { after: Seconds; before: Seconds }, zone: Zone): { start: Seconds; end: Seconds; partial: boolean }[] {
  const out: { start: Seconds; end: Seconds; partial: boolean }[] = [];
  const c = civil(w.after * 1000, zone);
  let start = midnight(c.year, c.month, c.day, zone);
  let d = new Date(Date.UTC(c.year, c.month - 1, c.day));
  while (start < w.before) {
    d = new Date(d.getTime() + 86_400_000);
    const end = midnight(d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate(), zone);
    out.push({ start: Math.max(start, w.after), end: Math.min(end, w.before), partial: start < w.after || end > w.before });
    start = end;
  }
  return out;
}

/** Adds hourly (or finer) buckets into the calendar days they fall in. */
export function foldIntoDays<B extends { start: Seconds; count: number }>(
  buckets: readonly B[],
  days: readonly { start: Seconds; end: Seconds }[],
): number[] {
  const sums = days.map(() => 0);
  let j = 0;
  for (const b of [...buckets].sort((x, y) => x.start - y.start)) {
    while (j < days.length && b.start >= days[j]!.end) j++;
    if (j >= days.length) break;
    if (b.start >= days[j]!.start) sums[j]! += b.count;
  }
  return sums;
}

/** A bucket clipped by the window (the first and last of a range) is drawn and exported as partial. */
export function isPartial(b: { start: Seconds; end: Seconds }, step: Seconds): boolean {
  return b.end - b.start < step;
}
