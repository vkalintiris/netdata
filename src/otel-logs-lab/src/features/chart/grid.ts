// The chart's buckets (design 3.1): the page asks steps of an hour or less on an origin that fits the zone
// of display; ranges drawn by day are asked hourly and added into the zone's calendar days here, so that
// days are true days of that zone across daylight-saving changes.

import type { Seconds, Window } from '../../api/wire';
import { calendarDays, gridFor, offsetSeconds, STEPS, type Zone } from '../../lib/time';

/** A bar of the chart: a grid bucket, or a calendar day, clipped to the window. */
export interface Edge {
  start: Seconds;
  end: Seconds;
  /** Clipped by the window: the first and last bars of a range. */
  partial: boolean;
}

export interface ChartGrid {
  /** The window and zone the grid was chosen for; another window or zone chooses afresh. */
  after: Seconds;
  before: Seconds;
  zone: Zone;
  /** What the timeline asks. */
  step: Seconds;
  origin: Seconds;
  byDay: boolean;
  /** The bars drawn, oldest first. */
  edges: Edge[];
}

/** About one bar per 4 px, within bounds that keep bars readable and answers small. */
export function targetBuckets(widthPx: number): number {
  return Math.max(12, Math.min(360, Math.floor(widthPx / 4)));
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

/**
 * The hourly (or finer) grid on which every calendar day of the zone starts: an hour for whole-hour zones,
 * less for zones whose offset changes by half an hour.
 */
function dayGrid(days: Edge[], w: Window, zone: Zone): { step: Seconds; origin: Seconds } {
  const boundaries = days.filter((d, i) => i > 0 || !d.partial).map((d) => d.start);
  if (boundaries.length === 0) {
    const off = offsetSeconds(zone, w.before * 1000);
    return { step: 3600, origin: ((-off % 3600) + 3600) % 3600 };
  }
  const first = boundaries[0]!;
  for (const step of [...STEPS].reverse()) {
    const origin = ((first % step) + step) % step;
    if (boundaries.every((t) => (t - origin) % step === 0)) return { step, origin };
  }
  return { step: 1, origin: 0 };
}

/** The grid for a window drawn in at most `target` bars. */
export function freshGrid(w: Window, zone: Zone, target: number): ChartGrid {
  const g = gridFor(w, target, zone);
  if (!g.byDay) return { after: w.after, before: w.before, zone, step: g.step, origin: g.origin, byDay: false, edges: gridEdges(w, g.step, g.origin) };
  const edges = calendarDays(w, zone);
  const { step, origin } = dayGrid(edges, w, zone);
  return { after: w.after, before: w.before, zone, step, origin, byDay: true, edges };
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
  return same && fresh.step === prev.step && fresh.origin === prev.origin && fresh.byDay === prev.byDay ? prev : fresh;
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
