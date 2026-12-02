// The chart's buckets (design 3.1): the page asks steps of an hour or less on an origin that fits the zone
// of display. Longer bars (2, 3, 6 or 12 hours, or a day) are groups of those buckets added here, anchored
// at the zone's midnights, so that days are true days of that zone across daylight-saving changes and the
// number of bars stays in one band instead of jumping between a few days and many hours.

import { BY_BUCKETS_MAX, type Seconds, type Window } from '../../api/wire';
import { civil, gridFor, offsetSeconds, STEPS, type Zone } from '../../lib/time';

/** A bar of the chart: a grid bucket, or a group of them, clipped to the window. */
export interface Edge {
  start: Seconds;
  end: Seconds;
  /** Clipped by the window: the first and last bars of a range. */
  partial: boolean;
}

/** Bars longer than an hour, in hours of the zone's clock; 24 is a calendar day. */
export const GROUP_HOURS = [2, 3, 6, 12, 24] as const;

export interface ChartGrid {
  /** The window and zone the grid was chosen for; another window or zone chooses afresh. */
  after: Seconds;
  before: Seconds;
  zone: Zone;
  /** What the timeline asks. */
  step: Seconds;
  origin: Seconds;
  /** Hours per bar when bars are groups of buckets (2 to 24); `null` when a bar is one bucket. */
  hours: number | null;
  /** The bars of the window chosen for, oldest first. */
  edges: Edge[];
}

/** About one bar per 5 px, kept in a band of 60 to 180 bars. */
export function targetBuckets(widthPx: number): number {
  return Math.max(60, Math.min(180, Math.floor(widthPx / 5)));
}

/** The grid's own bars, `[origin + k·step, …)` clipped to the window. */
export function gridEdges(w: Window, step: Seconds, origin: Seconds): Edge[] {
  const out: Edge[] = [];
  let start = origin + Math.floor((w.after - origin) / step) * step;
  for (; start < w.before; start += step) {
    const a = Math.max(start, w.after);
    const b = Math.min(start + step, w.before);
    out.push({ start: a, end: b, partial: b - a < step });
  }
  return out;
}

/** The instant the zone's clock reads `hour`:00 on a civil day (hour 24 is the next midnight). */
function localInstant(year: number, month: number, day: number, hour: number, zone: Zone): Seconds {
  const guess = Date.UTC(year, month - 1, day, hour) / 1000;
  let t = guess - offsetSeconds(zone, guess * 1000);
  // A second pass settles the offset when the guess fell on the other side of a change.
  t = guess - offsetSeconds(zone, t * 1000);
  return t;
}

/** Bars of `hours` hours of the zone's clock, starting at each local midnight, clipped to the window. */
export function clockEdges(w: Window, hours: number, zone: Zone): Edge[] {
  const out: Edge[] = [];
  const c = civil(w.after * 1000, zone);
  for (let d = new Date(Date.UTC(c.year, c.month - 1, c.day)); ; d = new Date(d.getTime() + 86_400_000)) {
    const [y, m, day] = [d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate()];
    if (localInstant(y, m, day, 0, zone) >= w.before) break;
    for (let h = 0; h < 24; h += hours) {
      const s = localInstant(y, m, day, h, zone);
      const e = localInstant(y, m, day, Math.min(24, h + hours), zone);
      if (e <= w.after || s >= w.before || e <= s) continue;
      out.push({ start: Math.max(s, w.after), end: Math.min(e, w.before), partial: s < w.after || e > w.before });
    }
  }
  return out;
}

/**
 * The step and origin to ask for bars that are groups: the largest step of an hour or less on which every
 * bar starts (an hour in most zones, half an hour where the clock moves by half an hour).
 */
function groupGrid(edges: Edge[], w: Window, zone: Zone): { step: Seconds; origin: Seconds } {
  const starts = edges.filter((e, i) => i > 0 || !e.partial).map((e) => e.start);
  if (starts.length === 0) {
    const off = offsetSeconds(zone, w.before * 1000);
    return { step: 3600, origin: ((-off % 3600) + 3600) % 3600 };
  }
  const first = starts[0]!;
  for (const step of [...STEPS].reverse()) {
    const origin = ((first % step) + step) % step;
    if (starts.every((t) => (t - origin) % step === 0)) return { step, origin };
  }
  return { step: 1, origin: 0 };
}

/** The bars of a grid over a window: the one chosen for, or a later one (live mode slides it). */
export function edgesOf(g: Pick<ChartGrid, 'step' | 'origin' | 'hours' | 'zone'>, w: Window): Edge[] {
  return g.hours === null ? gridEdges(w, g.step, g.origin) : clockEdges(w, g.hours, g.zone);
}

/** The grid for a window drawn in at most `target` bars (more only when even days exceed it). */
export function freshGrid(w: Window, zone: Zone, target: number): ChartGrid {
  const g = gridFor(w, target, zone);
  const base = { after: w.after, before: w.before, zone };
  if (!g.byDay) return { ...base, step: g.step, origin: g.origin, hours: null, edges: gridEdges(w, g.step, g.origin) };
  const span = w.before - w.after;
  const hours = GROUP_HOURS.find((h) => span / (h * 3600) <= target) ?? 24;
  const edges = clockEdges(w, hours, zone);
  return { ...base, ...groupGrid(edges, w, zone), hours, edges };
}

/**
 * Keeps the previous grid while it still fits the width reasonably, so that a resize near a threshold
 * does not re-ask the timeline back and forth.
 */
export function chooseGrid(w: Window, zone: Zone, target: number, prev: ChartGrid | null): ChartGrid {
  const same = prev !== null && prev.after === w.after && prev.before === w.before && prev.zone === zone;
  if (same) {
    const n = prev.edges.length;
    if (n <= target * 1.2 && n >= target * 0.4) return prev;
  }
  const fresh = freshGrid(w, zone, target);
  // The same grid keeps its identity, so that callers can compare by reference.
  return same && fresh.step === prev.step && fresh.origin === prev.origin && fresh.hours === prev.hours ? prev : fresh;
}

/** The index of the bar holding instant `t` (seconds, fractional allowed), or `null` outside. */
export function edgeAt(edges: readonly Edge[], t: number): number | null {
  let lo = 0;
  let hi = edges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const e = edges[mid]!;
    if (t < e.start) hi = mid - 1;
    else if (t >= e.end) lo = mid + 1;
    else return mid;
  }
  return null;
}

/**
 * What the timeline asks for a grid: its step and origin, except that a breakdown by a field (`by`) over more
 * than `BY_BUCKETS_MAX` buckets (more than 83 days of hours) asks a multiple of the step, which grouped bars
 * still add up from. The multiple divides the bars' hours; one on which every bar starts is preferred. Where
 * none does (a change of the clock in the window), a bucket at a day's edge goes whole to the bar its start
 * is in: the bars there are off by up to an hour, the total is not.
 */
export function timelineStep(g: Pick<ChartGrid, 'step' | 'origin' | 'hours' | 'edges'>, w: Window, by: boolean): { step: Seconds; origin: Seconds } {
  const span = w.before - w.after;
  if (!by || Math.ceil(span / g.step) <= BY_BUCKETS_MAX || g.hours === null) return { step: g.step, origin: g.origin };
  const barSeconds = g.hours * 3600;
  const starts = g.edges.filter((e, i) => i > 0 || !e.partial).map((e) => e.start);
  let fallback: { step: Seconds; origin: Seconds } | null = null;
  for (let k = 2; g.step * k <= barSeconds; k++) {
    const step = g.step * k;
    if (barSeconds % step !== 0 || Math.ceil(span / step) > BY_BUCKETS_MAX) continue;
    const first = starts[0] ?? g.origin;
    const origin = ((first % step) + step) % step;
    if (starts.every((t) => (t - origin) % step === 0)) return { step, origin };
    fallback ??= { step, origin };
  }
  return fallback ?? { step: barSeconds, origin: ((g.origin % barSeconds) + barSeconds) % barSeconds };
}
