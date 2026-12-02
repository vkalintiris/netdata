// The numbers the chart draws, the legend names and the table exports (design 3.3): the answer's buckets
// added into the bars, the series (levels, or the top values of a field with "other", "no value", "values
// not listed" and "not counted"), and what is known about each bar (counted, partial, may still grow).

import type { Bucket, Seconds, TimelineAnswer, Window } from '../../api/wire';
import { LEVEL_VALUES, lookOf } from '../../lib/level';
import type { Edge } from './grid';
import { edgeAt } from './grid';

/** How many values of a field the chart may show as series of their own; the rest are folded into "other". */
export const TOP_CHOICES = [8, 16, 32] as const;
export const TOP_VALUES = TOP_CHOICES[0];

export type SeriesKind = 'all' | 'level' | 'value' | 'other' | 'none' | 'unlisted' | 'uncounted';

export interface Series {
  id: string;
  kind: SeriesKind;
  /** The value a legend entry filters on (`level` and `value` series; `null` for "no value"). */
  value?: string | null;
  name: string;
  /** A short sign next to the colour, so that colour is never the only sign. */
  mark: string;
  color: string;
  total: number;
  /**
   * A `value` series whose name is only the first 256 bytes of longer values (R10): it counts every value
   * starting with it, and no exact condition can be made from it. Its `name` ends with "…".
   */
  cut?: boolean;
}

export type Coverage = 'full' | 'part' | 'none';

export interface Bar extends Edge {
  /** Matches counted in the bar so far. */
  count: number;
  /** Per series, in the order of `series`. */
  values: number[];
  coverage: Coverage;
  /** Newer than `settled_before`: records may still arrive. */
  growing: boolean;
}

export interface ChartModel {
  bars: Bar[];
  series: Series[];
  /** The sum of the bars' counts: the one total of the page. */
  total: number;
  /**
   * Whether the series add up to each bar's count. A record with several values of the field is counted
   * under each, so for such fields they do not, and must not be drawn as shares of a whole.
   */
  partition: boolean;
  /** Some bar's series add to more than its count: records with several values. */
  overlap: boolean;
  /** Some bar's series add to less than its count, which a correct answer never gives. */
  short: boolean;
}

/** Fixed colours for the top values, chosen to read on light and dark; repeated past eight, told apart by number. */
export const VALUE_COLORS = ['#4e79a7', '#f28e2b', '#59a14f', '#e15759', '#76b7b2', '#c9a40a', '#b07aa1', '#9c755f'];
const OTHER = { name: 'other', mark: '+', color: '#8f9bb3' };
const NONE = { name: 'no value', mark: '–', color: '#a8a29e' };
const UNLISTED = { name: 'values not listed', mark: '…', color: '#78716c' };
const UNCOUNTED = { name: 'not counted', mark: '×', color: '#57534e' };

const keyOf = (v: string | null) => (v === null ? '\u0000' : `=${v}`);

interface Folded {
  count: number;
  by: Map<string, { value: string | null; n: number }>;
  uncounted: number;
  unlisted: number;
  /** Some bucket of the bar had series adding to more (`over`) or less (`short`) than its count. */
  over: boolean;
  short: boolean;
}

function fold(edges: readonly Edge[], buckets: readonly Bucket[]): Folded[] {
  const out: Folded[] = edges.map(() => ({ count: 0, by: new Map(), uncounted: 0, unlisted: 0, over: false, short: false }));
  for (const b of buckets) {
    const i = edgeAt(edges, b.start);
    if (i === null) continue;
    const f = out[i]!;
    f.count += b.count;
    f.uncounted += b.uncounted ?? 0;
    f.unlisted += b.unlisted ?? 0;
    let sum = (b.uncounted ?? 0) + (b.unlisted ?? 0);
    for (const [value, n] of b.by ?? []) {
      const k = keyOf(value);
      const prev = f.by.get(k);
      f.by.set(k, { value, n: (prev?.n ?? 0) + n });
      sum += n;
    }
    if (sum > b.count) f.over = true;
    if (sum < b.count) f.short = true;
  }
  return out;
}

function coverageOf(e: Edge, covered: Window | null): Coverage {
  if (!covered || e.end <= covered.after || e.start >= covered.before) return 'none';
  return e.start >= covered.after && e.end <= covered.before ? 'full' : 'part';
}

export interface ModelInput {
  edges: readonly Edge[];
  /** The timeline added over the parts so far; `null` before the first part. */
  timeline: TimelineAnswer | null;
  /** The `by` asked; `undefined` asks only the count. */
  by: string | undefined;
  covered: Window | null;
  settledBefore: Seconds | null;
  /** How many values of a field get series of their own (default `TOP_VALUES`). */
  top?: number;
}

export function buildModel({ edges, timeline, by, covered, settledBefore, top = TOP_VALUES }: ModelInput): ChartModel {
  const folded = fold(edges, timeline?.buckets ?? []);
  const totals = new Map<string, { value: string | null; n: number }>();
  let uncounted = 0;
  let unlisted = 0;
  for (const f of folded) {
    uncounted += f.uncounted;
    unlisted += f.unlisted;
    for (const [k, x] of f.by) totals.set(k, { value: x.value, n: (totals.get(k)?.n ?? 0) + x.n });
  }

  // Each series takes its numbers from the keys it stands for.
  const series: Series[] = [];
  const members: string[][] = [];
  const add = (s: Omit<Series, 'total'>, keys: string[]) => {
    series.push({ ...s, total: keys.reduce((t, k) => t + (totals.get(k)?.n ?? 0), 0) });
    members.push(keys);
  };

  if (by === undefined) {
    series.push({ id: 'all', kind: 'all', name: 'matches', mark: '', color: '#64748b', total: 0 });
    members.push([]);
  } else if (by === 'level') {
    for (const level of LEVEL_VALUES) {
      const k = keyOf(level);
      if (!totals.get(k)?.n) continue;
      const look = lookOf(level);
      add({ id: `level${k}`, kind: 'level', value: level, name: look.name, mark: look.letter, color: look.color }, [k]);
    }
  } else {
    const values = [...totals.entries()]
      .filter(([, x]) => x.value !== null && x.n > 0)
      .sort((a, b) => b[1].n - a[1].n || (a[1].value! < b[1].value! ? -1 : 1));
    const cut = new Set(timeline?.cut ?? []);
    values.slice(0, top).forEach(([k, x], i) => {
      const isCut = cut.has(x.value!);
      const name = x.value === '' ? '(empty)' : isCut ? `${x.value!}…` : x.value!;
      add({ id: `value${k}`, kind: 'value', value: x.value, name, mark: String(i + 1), color: VALUE_COLORS[i % VALUE_COLORS.length]!, ...(isCut ? { cut: true } : {}) }, [k]);
    });
    const rest = values.slice(top).map(([k]) => k);
    if (rest.length > 0) add({ id: 'other', kind: 'other', ...OTHER }, rest);
    if (totals.get(keyOf(null))?.n) add({ id: 'none', kind: 'none', value: null, ...NONE }, [keyOf(null)]);
  }
  if (by !== undefined && unlisted > 0) series.push({ id: 'unlisted', kind: 'unlisted', ...UNLISTED, total: unlisted });
  if (by !== undefined && uncounted > 0) series.push({ id: 'uncounted', kind: 'uncounted', ...UNCOUNTED, total: uncounted });

  const bars: Bar[] = folded.map((f, i) => {
    const e = edges[i]!;
    const values = series.map((s, j) => {
      if (s.kind === 'all') return f.count;
      if (s.kind === 'uncounted') return f.uncounted;
      if (s.kind === 'unlisted') return f.unlisted;
      return members[j]!.reduce((t, k) => t + (f.by.get(k)?.n ?? 0), 0);
    });
    return {
      ...e,
      count: f.count,
      values,
      coverage: coverageOf(e, covered),
      growing: settledBefore !== null && e.end > settledBefore,
    };
  });
  if (series[0]?.kind === 'all') series[0].total = bars.reduce((t, b) => t + b.count, 0);

  const overlap = by !== undefined && folded.some((f) => f.over);
  const short = by !== undefined && folded.some((f) => f.short);
  return { bars, series, total: bars.reduce((t, b) => t + b.count, 0), partition: !overlap && !short, overlap, short };
}

/** The live head of a view: when it was last counted again (`null` before the first time). */
export interface HeadView {
  at: number | null;
}

/**
 * What the chart draws over: the question's window, or while live the window the view slid to (from its
 * first kept bucket to the newest refresh), with the refreshed head counted.
 */
export function shown(query: Window, view: { window: Window | null; covered: Window | null; head: HeadView | null }): { window: Window; covered: Window | null } {
  if (!view.head || view.head.at === null || !view.window) return { window: query, covered: view.covered };
  const covered = view.covered ? { after: view.covered.after, before: view.window.before } : null;
  return { window: view.window, covered };
}
