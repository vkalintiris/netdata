// Times the user types and the ranges they make (design 3.1). A time is read in the zone of display
// unless it names its own offset; ranges are whole seconds, instants keep nanoseconds.

import { secondsToNanos, type Seconds, type Window } from '../../api/wire';
import { formatSeconds, offsetSeconds, zoneLabel, type Zone } from '../../lib/time';
import { parseSpan, type Range } from '../../state/address';

export type Parsed<T> = { ok: true; value: T } | { ok: false; error: string };

const INSTANT_RE =
  /^\s*(\d{4})-(\d{2})-(\d{2})(?:[ T]+(\d{2}):(\d{2})(?::(\d{2})(?:[.,](\d{1,9}))?)?)?\s*(Z|UTC|[+-]\d{2}:?\d{2})?\s*$/i;

export const INSTANT_HINT = 'YYYY-MM-DD HH:MM:SS';

/** Milliseconds of a wall-clock reading in a zone; a second pass settles a daylight-saving change. */
export function civilToMillis(y: number, mo: number, d: number, h: number, mi: number, s: number, zone: Zone): number {
  const guess = Date.UTC(y, mo - 1, d, h, mi, s);
  const first = guess - offsetSeconds(zone, guess) * 1000;
  return guess - offsetSeconds(zone, first) * 1000;
}

function explicitOffsetSeconds(tz: string): number {
  if (/^(z|utc)$/i.test(tz)) return 0;
  const m = /^([+-])(\d{2}):?(\d{2})$/.exec(tz)!;
  return (m[1] === '-' ? -1 : 1) * (Number(m[2]) * 3600 + Number(m[3]) * 60);
}

/** An instant in nanoseconds: "2026-12-01 14:03:10.123456789", with an optional "Z" or "+02:00". */
export function parseInstant(text: string, zone: Zone): Parsed<bigint> {
  const m = INSTANT_RE.exec(text);
  if (!m) return { ok: false, error: `Write a time as ${INSTANT_HINT}.` };
  const [y, mo, d, h, mi, s] = [1, 2, 3, 4, 5, 6].map((i) => Number(m[i] ?? 0)) as [number, number, number, number, number, number];
  const day = new Date(Date.UTC(y, mo - 1, d));
  if (mo < 1 || mo > 12 || day.getUTCMonth() !== mo - 1 || day.getUTCDate() !== d) return { ok: false, error: 'No such date.' };
  if (h > 23 || mi > 59 || s > 59) return { ok: false, error: 'No such time of day.' };
  const ms = m[8] ? Date.UTC(y, mo - 1, d, h, mi, s) - explicitOffsetSeconds(m[8]) * 1000 : civilToMillis(y, mo, d, h, mi, s, zone);
  const frac = BigInt((m[7] ?? '').padEnd(9, '0'));
  return { ok: true, value: secondsToNanos(Math.floor(ms / 1000)) + frac };
}

/** An absolute range from two typed times; `to` is the exclusive end, as everywhere on the page. */
export function parseAbsolute(from: string, to: string, zone: Zone): Parsed<Window> {
  const a = parseInstant(from, zone);
  if (!a.ok) return { ok: false, error: `From: ${a.error}` };
  const b = parseInstant(to, zone);
  if (!b.ok) return { ok: false, error: `To: ${b.error}` };
  if (a.value % 1_000_000_000n !== 0n || b.value % 1_000_000_000n !== 0n) return { ok: false, error: 'A range is in whole seconds.' };
  const after = Number(a.value / 1_000_000_000n);
  const before = Number(b.value / 1_000_000_000n);
  if (after >= before) return { ok: false, error: 'The end must be after the start.' };
  return { ok: true, value: { after, before } };
}

const SPAN_UNITS: [number, string][] = [
  [86_400, 'day'],
  [3_600, 'hour'],
  [60, 'minute'],
  [1, 'second'],
];

const UNIT_WORDS: [RegExp, string][] = [
  [/^(s|secs?|seconds?)$/, 's'],
  [/^(m|mins?|minutes?)$/, 'm'],
  [/^(h|hrs?|hours?)$/, 'h'],
  [/^(d|days?)$/, 'd'],
  [/^(w|wks?|weeks?)$/, 'w'],
];

/**
 * A typed relative range in seconds, or `null`: "90m", "3h", and the words people type into a box named
 * "Last …" ("last 45 minutes", "2 days", "1 week") read as the address's short form.
 */
export function parseTypedSpan(text: string): number | null {
  const m = /^\s*(?:last\s+)?(\d+)\s*([a-z]+)\s*$/i.exec(text);
  if (!m) return null;
  const word = m[2]!.toLowerCase();
  const unit = UNIT_WORDS.find(([re]) => re.test(word));
  return unit ? parseSpan(`${m[1]}${unit[1]}`) : null;
}

/** "5 minutes", "24 hours", "7 days": days only from two days on, so that 24h reads as hours. */
export function humanSpan(seconds: number): string {
  for (const [n, name] of SPAN_UNITS) {
    if (seconds % n !== 0) continue;
    if (n === 86_400 && seconds < 2 * 86_400) continue;
    const k = seconds / n;
    return `${k} ${name}${k === 1 ? '' : 's'}`;
  }
  return `${seconds} seconds`;
}

/**
 * A window in words with its zone: "2026-03-28 10:00:00 to 2026-03-29 10:00:00 UTC+01:00". The date of the
 * end is said only when it differs; each end has its own offset when a daylight-saving change lies between.
 */
export function windowWords(after: Seconds, before: Seconds, zone: Zone): string {
  const from = formatSeconds(after, zone);
  const to = formatSeconds(before, zone);
  const end = from.slice(0, 10) === to.slice(0, 10) ? to.slice(11) : to;
  const a = zoneLabel(zone, after * 1000);
  const b = zoneLabel(zone, before * 1000);
  return a === b ? `${from} to ${end} ${a}` : `${from} ${a} to ${end} ${b}`;
}

/** The words of the range button, the zone included. */
export function rangeLabel(r: Range, zone: Zone): string {
  return r.kind === 'relative' ? `Last ${humanSpan(r.seconds)}` : windowWords(r.after, r.before, zone);
}

/** Where an instant falls against the window. */
export function placeOf(w: Window, ns: bigint): 'before' | 'inside' | 'after' {
  if (ns < secondsToNanos(w.after)) return 'before';
  if (ns >= secondsToNanos(w.before)) return 'after';
  return 'inside';
}

/** Room left between a widened edge and the instant, so that the list has rows on both sides of it. */
export const WIDEN_MARGIN: Seconds = 60;

/**
 * The range that also holds `ns`, keeping the end it does not need to move. A relative range stays
 * relative (and live); it cannot reach into the future. `null` when no range can hold it.
 */
export function widenedRange(r: Range, w: Window, ns: bigint, nowMs: number): Range | null {
  const t = Number(ns / 1_000_000_000n);
  if (r.kind === 'relative') {
    const end = Math.floor(nowMs / 1000) + 1;
    if (t >= end) return null;
    if (t >= w.after) return r;
    const span = Math.ceil((end - t + WIDEN_MARGIN) / 60) * 60;
    return { kind: 'relative', seconds: span };
  }
  if (t < w.after) return { kind: 'absolute', after: t - WIDEN_MARGIN, before: w.before };
  if (t >= w.before) return { kind: 'absolute', after: w.after, before: t + WIDEN_MARGIN };
  return r;
}

/** The list's anchor for an instant (the `anchor` parameter's form). */
export const anchorOf = (ns: bigint) => `t:${ns.toString()}`;
