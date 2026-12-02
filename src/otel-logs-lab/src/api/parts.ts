// The one module through which the page asks questions whose answers arrive in parts (design 2.2, 3.9).
//
// A question is a request without its `next`; its key is derived from it, so a changed request is a new
// question. A runner holds one question at a time: it sends the request, adds each answer's part, echoes
// `status.next` to continue, and applies the rules of 3.9: continue by itself until complete or until
// 20 seconds of server time were used, then wait for "continue"; "stop" at any time; abort on a new
// question; drop any answer that is not the answer to the request in flight; retry busy answers with a
// spread, growing delay. Parts wholly before `settled_before` go to a cache, so that asking the same
// question again (back and forward) shows them at once and asks only for the rest.

import { callOutcomes } from './calls';
import { ApiError, isTransient, type ApiFailure, type Transport } from './client';
import {
  isBusy,
  scopeOf,
  type Anchor,
  type Answers,
  type BusyAnswer,
  type OpName,
  type Bucket,
  type Count,
  type CountedValues,
  type FieldInfo,
  type Issue,
  type Next,
  type Remaining,
  type Requests,
  type Resource,
  type Row,
  type Scope,
  type Status,
  type TimelineAnswer,
  type UncountableValues,
  type Window,
} from './wire';

export type PartOp = 'rows' | 'stats' | 'fields' | 'suggest';

// ---------------------------------------------------------------------------
// Identity of a question

/** JSON with object keys sorted, so that two equal requests give the same text. */
export function stableStringify(v: unknown): string {
  if (v === undefined) return 'null';
  if (v === null || typeof v !== 'object') return JSON.stringify(v);
  if (Array.isArray(v)) return `[${v.map(stableStringify).join(',')}]`;
  const entries = Object.entries(v as Record<string, unknown>)
    .filter(([, x]) => x !== undefined)
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return `{${entries.map(([k, x]) => `${JSON.stringify(k)}:${stableStringify(x)}`).join(',')}}`;
}

/** The key of a question: its operation and its request without the continuation. */
export function questionKey<O extends PartOp>(op: O, request: Requests[O]): string {
  const { next: _next, ...question } = request as Requests[O] & { next?: Next };
  return `${op}:${stableStringify(question)}`;
}

/** A short label of a key, for the page and tests to tell questions apart. */
export function shortKey(key: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < key.length; i++) h = Math.imul(h ^ key.charCodeAt(i), 0x01000193);
  return (h >>> 0).toString(36);
}

// ---------------------------------------------------------------------------
// How parts add, per kind

export interface PartSpec<O extends PartOp, Acc> {
  op: O;
  empty(request: Requests[O]): Acc;
  /** Adds one part. Pure: returns a new accumulation and leaves its inputs as they were. */
  add(acc: Acc, answer: Answers[O]): Acc;
  /** The window the question is about, for coverage and the estimate. */
  window(request: Requests[O]): Window;
  /**
   * The part of the window the walk can cover, for the estimate when it differs from the window (rows from
   * an anchor in the middle walk one side of it).
   */
  walk?(request: Requests[O]): Window;
  /** The question is answered before its window ends (rows: the page is full). */
  satisfied?(acc: Acc, request: Requests[O], target: number): boolean;
  /** The same question over a part of its window; present when settled parts may be cached. */
  narrow?(request: Requests[O], w: Window): Requests[O];
  /** Issues that are normal progress for this operation: not kept, so never shown (suggest's `budget`). */
  quiet?(issue: Issue): boolean;
}

// rows: rows append in page order; resources and scopes are interned and rows re-indexed.

export interface RowsAcc {
  rows: Row[];
  resources: Resource[];
  scopes: Scope[];
  /** Content keys of `resources` and `scopes`, for interning. */
  readonly resourceIndex: ReadonlyMap<string, number>;
  readonly scopeIndex: ReadonlyMap<string, number>;
  /** Rows handed over to the caller and forgotten (`PartsRunner.take` with `forgetRows`). */
  taken?: number;
}

/** For `PartsRunner.take`: forgets the rows handed over; resources and scopes stay, rows refer to them. */
export const forgetRows = (acc: RowsAcc): RowsAcc => ({ ...acc, rows: [], taken: (acc.taken ?? 0) + acc.rows.length });

/** Seconds of an anchor: its `time`, or the time an id starts with. */
function anchorSeconds(a: Anchor): number | null {
  const digits = 'time' in a ? a.time : /^\d+/.exec(a.id)?.[0];
  return digits ? Number(BigInt(digits) / 1_000_000_000n) : null;
}

export const rowsSpec: PartSpec<'rows', RowsAcc> = {
  op: 'rows',
  empty: () => ({ rows: [], resources: [], scopes: [], resourceIndex: new Map(), scopeIndex: new Map() }),
  add(acc, answer) {
    const resources = acc.resources.slice();
    const scopes = acc.scopes.slice();
    const resourceIndex = new Map(acc.resourceIndex);
    const scopeIndex = new Map(acc.scopeIndex);
    const intern = <T>(item: T, list: T[], index: Map<string, number>): number => {
      const k = stableStringify(item);
      let i = index.get(k);
      if (i === undefined) {
        i = list.length;
        list.push(item);
        index.set(k, i);
      }
      return i;
    };
    const resMap = answer.resources.map((r) => intern(r, resources, resourceIndex));
    // `scopeOf` again here: a transport other than the client (a test's, the fake in-process) hands on the wire's form.
    const scopeMap = answer.scopes.map((s) => intern(scopeOf(s), scopes, scopeIndex));
    const rows = acc.rows.slice();
    for (const row of answer.rows) {
      const resource = resMap[row.resource];
      const scope = scopeMap[row.scope];
      if (resource === undefined || scope === undefined) throw new Error(`row ${row.id} refers to a missing resource or scope`);
      rows.push({ ...row, resource, scope });
    }
    return { rows, resources, scopes, resourceIndex, scopeIndex, ...(acc.taken ? { taken: acc.taken } : {}) };
  },
  window: (r) => ({ after: r.query.after, before: r.query.before }),
  walk(r) {
    const w = { after: r.query.after, before: r.query.before };
    const at = r.anchor && !r.next ? anchorSeconds(r.anchor) : null;
    if (at === null || at < w.after || at >= w.before) return w;
    return r.direction === 'forward' ? { after: at, before: w.before } : { after: w.after, before: at + 1 };
  },
  satisfied: (acc, _r, target) => acc.rows.length + (acc.taken ?? 0) >= target,
  // A part stopped by its time budget is the normal walk, said by `next` (seen on `q90`: every page of a rare
  // search over the day carried it, and the list said "the walk ended at its time budget" after it ended).
  quiet: (issue) => issue.kind === 'budget',
};

// stats: pieces of a slot add (count, each series, `uncounted`, `unlisted`); values add per key and value.

/**
 * A key's values added over calls.
 * - Counted: `matches` holds every matching record of the key's own-key rule, those of calls that could not
 *   count the key included, so it is the M of "in N of M records". `uncounted` is the part of `matches`
 *   whose values were not counted (files where the key has too many values). For a single-valued key,
 *   the values plus `null` plus `uncounted` make `matches` (unless `truncated`).
 * - `uncountableParts`: calls in which no file could count the key (`countable: false`); their records are
 *   in `matches` and `uncounted`, and `distinctAtLeast` is the most distinct values one of their files had.
 * - Not countable: no call counted the key; `uncountableParts` are those calls, `uncounted` their records.
 */
export type MergedValues =
  | (CountedValues & { uncountableParts: number; distinctAtLeast: number; uncounted: number })
  | (UncountableValues & { uncountableParts: number; uncounted: number });

export interface StatsAcc {
  /**
   * One bucket per slot with a match, sorted by start, its `start` and `end` the slot clipped to the
   * question's window (whichever calls its pieces came from); `by` sorted by count, largest first, then by
   * value, "no value" last; `uncounted` and `unlisted` only when above 0.
   */
  timeline: TimelineAnswer | null;
  /** The question's window, which clips the slots. */
  window: Window;
  /** In the order of the request. */
  values: MergedValues[];
}

const nullKey = (v: string | null) => (v === null ? '\u0000null' : `=${v}`);

function byCount(x: Count, y: Count): number {
  return y[1] - x[1] || compareValues(x[0], y[0]);
}

function addCounts(a: Count[] | undefined, b: Count[] | undefined): Count[] | undefined {
  if (!a && !b) return undefined;
  const m = new Map<string, Count>();
  for (const [v, n] of a ?? []) m.set(nullKey(v), [v, n]);
  for (const [v, n] of b ?? []) {
    const k = nullKey(v);
    const prev = m.get(k);
    m.set(k, [v, (prev?.[1] ?? 0) + n]);
  }
  return [...m.values()].sort(byCount);
}

function compareValues(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  return a < b ? -1 : 1;
}

/** The slot of a bucket on its grid: `floor((start − origin) / step)`. */
export function slotIndex(start: number, step: number, origin: number): number {
  return Math.floor((start - origin) / step);
}

/**
 * Pieces of the same slot add, whatever their `start`: the plugin clips a slot to each call's covered part,
 * and the head of a cached question is asked over a narrower window. A merged bucket spans its slot within
 * `w`, so that any split of the window into calls gives the same buckets.
 */
function addBuckets(a: Bucket[], b: Bucket[], step: number, origin: number, w: Window): Bucket[] {
  const m = new Map<number, Bucket>();
  for (const x of a) m.set(slotIndex(x.start, step, origin), x);
  for (const x of b) {
    const slot = slotIndex(x.start, step, origin);
    const prev = m.get(slot);
    const start = origin + slot * step;
    const merged: Bucket = { start: Math.max(start, w.after), end: Math.min(start + step, w.before), count: (prev?.count ?? 0) + x.count };
    const by = addCounts(prev?.by, x.by);
    if (by) merged.by = by;
    const uncounted = (prev?.uncounted ?? 0) + (x.uncounted ?? 0);
    if (uncounted > 0) merged.uncounted = uncounted;
    const unlisted = (prev?.unlisted ?? 0) + (x.unlisted ?? 0);
    if (unlisted > 0) merged.unlisted = unlisted;
    m.set(slot, merged);
  }
  return [...m.values()].sort((x, y) => x.start - y.start);
}

/** The bucket's place on the timeline's grid: the start of its full step. */
function slotOf(t: TimelineAnswer, start: number): number {
  return t.origin + slotIndex(start, t.step, t.origin) * t.step;
}

/**
 * Live (design 3.8): the buckets of `base` whose grid slot starts at or after `from` are REPLACED by those of
 * `head` (an answer asked again over `[from, …)`); earlier buckets stay. Pure.
 */
export function replaceFrom(base: TimelineAnswer, head: TimelineAnswer, from: number): TimelineAnswer {
  const kept = base.buckets.filter((b) => slotOf(base, b.start) < from);
  const added = head.buckets.filter((b) => slotOf(head, b.start) >= from);
  const out: TimelineAnswer = { ...base, buckets: [...kept, ...added].sort((x, y) => x.start - y.start) };
  const cut = unionCut(base.cut, head.cut);
  if (cut) out.cut = cut;
  return out;
}

/** Drops whole the buckets that end at or before `after` (they left a sliding range). Pure. */
export function dropBefore(t: TimelineAnswer, after: number): TimelineAnswer {
  return { ...t, buckets: t.buckets.filter((b) => b.end > after) };
}

/**
 * Cut texts of two answers. Series and values merge by text, so two parts that cut different long values to
 * one text are one entry (as the plugin merges them within a part), and an entry is cut when any part says
 * so: a value exactly 256 bytes long counts under the cut text of longer values that start with it.
 */
export function unionCut(a: readonly string[] | undefined, b: readonly string[] | undefined): string[] | undefined {
  if (!a?.length && !b?.length) return undefined;
  const out = [...(a ?? [])];
  for (const x of b ?? []) if (!out.includes(x)) out.push(x);
  return out;
}

/** The records of a call that could not be counted by `key` in its `values` section. */
function uncountedValues(issues: readonly Issue[] | undefined, key: string): number {
  let n = 0;
  for (const i of issues ?? []) if (i.kind === 'uncounted' && i.section === 'values' && i.key === key) n += i.records;
  return n;
}

/** Adds one call's values of a key; `records` are that call's uncounted records of the key. */
function addValues(a: MergedValues | undefined, b: CountedValues | UncountableValues, records: number): MergedValues {
  if (!b.countable) {
    if (!a) return { key: b.key, countable: false, distinct_at_least: b.distinct_at_least, uncountableParts: 1, uncounted: records };
    if (!a.countable)
      return {
        key: a.key,
        countable: false,
        distinct_at_least: Math.max(a.distinct_at_least, b.distinct_at_least),
        uncountableParts: a.uncountableParts + 1,
        uncounted: a.uncounted + records,
      };
    return {
      ...a,
      matches: a.matches + records,
      uncounted: a.uncounted + records,
      uncountableParts: a.uncountableParts + 1,
      distinctAtLeast: Math.max(a.distinctAtLeast, b.distinct_at_least),
    };
  }
  if (!a) return { ...b, values: b.values.slice(), uncountableParts: 0, distinctAtLeast: 0, uncounted: records };
  if (!a.countable)
    return {
      ...b,
      values: b.values.slice(),
      matches: b.matches + a.uncounted,
      uncounted: records + a.uncounted,
      uncountableParts: a.uncountableParts,
      distinctAtLeast: a.distinct_at_least,
    };
  const cut = unionCut(a.cut, b.cut);
  return {
    key: a.key,
    countable: true,
    matches: a.matches + b.matches,
    null: a.null + b.null,
    values: addCounts(a.values, b.values) ?? [],
    truncated: a.truncated || b.truncated,
    ...(cut ? { cut } : {}),
    uncountableParts: a.uncountableParts,
    distinctAtLeast: a.distinctAtLeast,
    uncounted: a.uncounted + records,
  };
}

export const statsSpec: PartSpec<'stats', StatsAcc> = {
  op: 'stats',
  empty: (r) => ({
    timeline: r.timeline
      ? { step: r.timeline.step, origin: r.timeline.origin, ...(r.timeline.by ? { by: r.timeline.by } : {}), buckets: [] }
      : null,
    window: { after: r.query.after, before: r.query.before },
    values: [],
  }),
  add(acc, answer) {
    let timeline = acc.timeline;
    if (answer.timeline) {
      const base = timeline ?? { ...answer.timeline, buckets: [] };
      timeline = { ...base, buckets: addBuckets(base.buckets, answer.timeline.buckets, base.step, base.origin, acc.window) };
      const cut = unionCut(base.cut, answer.timeline.cut);
      if (cut) timeline.cut = cut;
    }
    let values = acc.values;
    if (answer.values) {
      const byKey = new Map(values.map((v) => [v.key, v]));
      const order = values.map((v) => v.key);
      for (const part of answer.values) {
        if (!byKey.has(part.key)) order.push(part.key);
        byKey.set(part.key, addValues(byKey.get(part.key), part, uncountedValues(answer.status.issues, part.key)));
      }
      values = order.map((k) => byKey.get(k)!);
    }
    return { timeline, window: acc.window, values };
  },
  window: (r) => ({ after: r.query.after, before: r.query.before }),
  narrow: (r, w) => ({ ...r, query: { ...r.query, after: w.after, before: w.before } }),
};

// fields: per key, kinds are joined and the highest class and service count kept.

export interface FieldsAcc {
  fields: FieldInfo[];
  services: number;
  /** The largest `matched` of the parts (names are not counted twice across parts). */
  matched: number;
  truncated: boolean;
}

const CLASS_RANK: Record<FieldInfo['class'], number> = { low: 0, mid: 1, high: 2 };

export const fieldsSpec: PartSpec<'fields', FieldsAcc> = {
  op: 'fields',
  empty: () => ({ fields: [], services: 0, matched: 0, truncated: false }),
  add(acc, answer) {
    const m = new Map(acc.fields.map((f) => [f.key, f]));
    for (const f of answer.fields) {
      const prev = m.get(f.key);
      m.set(
        f.key,
        prev
          ? {
              key: f.key,
              kinds: [...new Set([...prev.kinds, ...f.kinds])],
              class: CLASS_RANK[f.class] > CLASS_RANK[prev.class] ? f.class : prev.class,
              services: Math.max(prev.services, f.services),
            }
          : f,
      );
    }
    const fields = [...m.values()].sort((a, b) => b.services - a.services || (a.key < b.key ? -1 : 1));
    return {
      fields,
      services: Math.max(acc.services, answer.services),
      matched: Math.max(acc.matched, answer.matched),
      truncated: acc.truncated || answer.truncated,
    };
  },
  window: (r) => ({ after: r.after, before: r.before }),
  // The plugin walks the files in parts, each stopped by its budget with this issue: the normal walk,
  // said by `next` (seen on a day of 2,000 files: two parts, the first with `budget`).
  quiet: (issue) => issue.kind === 'budget',
};

/** A value of `suggest`. */
export interface SuggestedValue {
  value: string;
  /**
   * Only the first 256 bytes of longer values (the answer's `cut`): it is not a value of any record, so it
   * must never go into an `in` condition. Offer it as text for `contains`, or not at all.
   */
  cut: boolean;
}

/**
 * The parts of a `suggest` question added in order, each value once: the first part holds the newest files'
 * values, so the order is the plugin's. At most `limit` values, as one call over the whole window would give.
 */
export interface SuggestAcc {
  items: SuggestedValue[];
  /** More values match than `limit` (the one call's `truncated`): the list is final for the whole window. */
  full: boolean;
  /** The request's `limit`. */
  limit: number;
}

export const suggestSpec: PartSpec<'suggest', SuggestAcc> = {
  op: 'suggest',
  empty: (r) => ({ items: [], full: false, limit: r.limit }),
  add(acc, answer) {
    const limit = acc.limit;
    const at = new Map<string, number>();
    const items = acc.items.slice();
    for (let i = 0; i < items.length; i++) at.set(items[i]!.value, i);
    const cut = new Set(answer.cut ?? []);
    let full = acc.full || answer.truncated;
    for (let i = 0; i < answer.values.length; i++) {
      const value = answer.values[i]!;
      const isCut = cut.has(i);
      const seen = at.get(value);
      if (seen !== undefined) {
        // The same first 256 bytes as an entry already listed: one entry, cut if either is.
        if (isCut && !items[seen]!.cut) items[seen] = { value, cut: true };
        continue;
      }
      if (items.length >= limit) {
        full = true;
        break;
      }
      at.set(value, items.length);
      items.push({ value, cut: isCut });
    }
    return { items, full, limit };
  },
  window: (r) => ({ after: r.after, before: r.before }),
  // A full list is final: continuing could not change it.
  satisfied: (acc) => acc.full,
  // The `budget` issue of a part stopped by its deadline is the normal walk, said by `next`.
  quiet: (issue) => issue.kind === 'budget',
};

// ---------------------------------------------------------------------------
// The cache of settled parts

/** The settled parts of one question: adjacent, newest first, and how to go on after them. */
export interface SettledRun {
  answers: unknown[];
  hull: Window;
  /** The continuation after the last part; `null` when the last part reached the window's end. */
  next: Next | null;
}

/** Keeps, per question, only parts wholly before `settled_before`. Bounded by questions, oldest dropped. */
export class SettledCache {
  private runs = new Map<string, SettledRun>();
  constructor(private readonly maxQuestions = 64) {}

  get(key: string): SettledRun | undefined {
    const run = this.runs.get(key);
    if (run) {
      this.runs.delete(key);
      this.runs.set(key, run);
    }
    return run;
  }

  /** Adds a part if it is settled and adjacent to the run already kept; returns whether it was kept. */
  offer(key: string, answer: { status: Status }): boolean {
    const { covered, settled_before, complete, next } = answer.status;
    if (!covered || covered.before > settled_before) return false;
    const run = this.runs.get(key);
    if (!run) {
      this.runs.set(key, { answers: [answer], hull: { ...covered }, next: complete ? null : (next ?? null) });
      while (this.runs.size > this.maxQuestions) this.runs.delete(this.runs.keys().next().value!);
      return true;
    }
    if (covered.before !== run.hull.after || run.next === null) return false;
    run.answers.push(answer);
    run.hull = { after: covered.after, before: run.hull.before };
    run.next = complete ? null : (next ?? null);
    return true;
  }

  /** Drops a run whose continuation could not be followed, so that it is not offered again. */
  forget(key: string): void {
    this.runs.delete(key);
  }

  get size(): number {
    return this.runs.size;
  }
}

// ---------------------------------------------------------------------------
// States

/**
 * The visible states of a part (3.9). "Counting" is about coverage; "incomplete" is about issues.
 * `retryAt` is on the runner's clock.
 */
export type PartState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'counting'; waiting: null | 'budget' | 'stopped' }
  | { kind: 'complete' }
  | { kind: 'incomplete'; issues: Issue[] }
  | { kind: 'failed'; failure: ApiFailure; message: string; retryAt: number | null }
  | { kind: 'busy'; attempt: number; retryAt: number };

export interface PartsSnapshot<Acc> {
  key: string | null;
  state: PartState;
  /** The parts added so far; `null` before the first part of this question. Never an older question's. */
  data: Acc | null;
  window: Window | null;
  /** The part of the window covered so far (the hull of the parts' `covered`). */
  covered: Window | null;
  /** Covered seconds over window seconds, 0 to 1. */
  coveredFraction: number;
  remaining: Remaining | null;
  /** How long the rest may take, from the rate observed so far; `null` when unknown or done. */
  estimateMs: number | null;
  /** Server time used by this question: `status.took_ms` of its calls, or their duration as the page saw it. */
  usedMs: number;
  parts: number;
  /** Parts shown from the settled cache. */
  cachedParts: number;
  issues: Issue[];
  searched: string[];
  settledBefore: number | null;
  /** There is a continuation: rows can load more, other kinds can continue. */
  hasMore: boolean;
  /** Answers dropped because they did not belong to the request in flight. */
  dropped: number;
}

const IDLE: PartsSnapshot<never> = {
  key: null,
  state: { kind: 'idle' },
  data: null,
  window: null,
  covered: null,
  coveredFraction: 0,
  remaining: null,
  estimateMs: null,
  usedMs: 0,
  parts: 0,
  cachedParts: 0,
  issues: [],
  searched: [],
  settledBefore: null,
  hasMore: false,
  dropped: 0,
};

// ---------------------------------------------------------------------------
// The runner

export interface Clock {
  now(): number;
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export const realClock: Clock = {
  now: () => performance.now(),
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (h) => globalThis.clearTimeout(h as ReturnType<typeof setTimeout>),
};

export interface RunnerOptions {
  transport: Transport;
  clock?: Clock;
  /** In [0, 1); spreads retries so that parts do not retry at the same moment. */
  random?: () => number;
  cache?: SettledCache;
  /** Server time a question may use before it waits for "continue" (3.9). */
  budgetMs?: number;
  busyMaxMs?: number;
  retryBaseMs?: number;
  retryMaxMs?: number;
}

export const BUDGET_MS = 20_000;
/**
 * At the 20-second mark, a walk whose estimate of what is left is under this goes on by itself, for this
 * much more server time, once: pausing with "less than a second left" helps nobody. Still not done after
 * that, it waits as at the mark.
 */
export const GRACE_MS = 5_000;

/** Attempts of a call that fails transiently (unreachable, 504, 5xx) before the state stays `failed`. */
export const MAX_ATTEMPTS = 5;

/** The wait before asking again after the `attempt`-th busy answer: growing, capped, spread. */
export function busyDelay(retryAfterMs: number, attempt: number, random: () => number = Math.random, maxMs = 10_000): number {
  const base = Math.max(retryAfterMs, 250) * 2 ** (attempt - 1);
  return Math.min(base, maxMs) * (0.5 + random());
}

/** The wait before trying again after the `attempt`-th transient failure: growing, capped, spread. */
export function retryDelay(attempt: number, random: () => number = Math.random, baseMs = 1000, maxMs = 30_000): number {
  return Math.min(baseMs * 2 ** (attempt - 1), maxMs) * (0.75 + random() / 2);
}

/** The state of a single call, for whoever shows it. */
export type CallState =
  | { kind: 'busy'; attempt: number; retryAt: number }
  | { kind: 'retrying'; failure: ApiFailure; attempt: number; retryAt: number };

export interface SingleCallOptions {
  signal?: AbortSignal;
  clock?: Clock;
  random?: () => number;
  /** Told when the call waits on a busy answer or a transient failure. */
  onState?: (s: CallState) => void;
}

/**
 * One call that is not a question in parts (`record`): busy answers and transient failures are retried with
 * the runner's delays and its cap; it resolves with the answer, or rejects with an `ApiError` (`aborted`
 * when the signal aborts).
 */
export async function singleCall<Op extends OpName>(
  transport: Transport,
  op: Op,
  request: Requests[Op],
  opts: SingleCallOptions = {},
): Promise<Answers[Op]> {
  const clock = opts.clock ?? realClock;
  const random = opts.random ?? Math.random;
  const signal = opts.signal ?? new AbortController().signal;
  const wait = (ms: number) =>
    new Promise<void>((resolve, reject) => {
      if (signal.aborted) return reject(new ApiError({ kind: 'aborted' }));
      const h = clock.setTimeout(() => {
        signal.removeEventListener('abort', onAbort);
        resolve();
      }, ms);
      const onAbort = () => {
        clock.clearTimeout(h);
        reject(new ApiError({ kind: 'aborted' }));
      };
      signal.addEventListener('abort', onAbort, { once: true });
    });
  let busy = 0;
  let failed = 0;
  for (;;) {
    if (signal.aborted) throw new ApiError({ kind: 'aborted' });
    let answer: Answers[Op] | BusyAnswer;
    try {
      answer = await transport(op, request, signal);
    } catch (e) {
      const failure: ApiFailure = e instanceof ApiError ? e.detail : { kind: 'unreachable', message: e instanceof Error ? e.message : String(e) };
      if (failure.kind === 'aborted' || signal.aborted) throw new ApiError({ kind: 'aborted' });
      failed++;
      if (!isTransient(failure) || failed >= MAX_ATTEMPTS) throw e instanceof ApiError ? e : new ApiError(failure);
      const delay = retryDelay(failed, random);
      opts.onState?.({ kind: 'retrying', failure, attempt: failed, retryAt: clock.now() + delay });
      await wait(delay);
      continue;
    }
    if (isBusy(answer)) {
      busy++;
      const delay = busyDelay(answer.status.retry_after_ms, busy, random);
      opts.onState?.({ kind: 'busy', attempt: busy, retryAt: clock.now() + delay });
      await wait(delay);
      continue;
    }
    return answer as Answers[Op];
  }
}

export interface Sample {
  usedMs: number;
  /** `status.remaining.files`, when the answer has it. */
  files: number | null;
  coveredSeconds: number;
}

interface QuestionState<O extends PartOp, Acc> {
  key: string;
  request: Requests[O];
  window: Window;
  target: number;
  acc: Acc | null;
  /** The request to send next; `null` when the question is complete. */
  pending: Requests[O] | null;
  /** While answering the head left out of a cached run: the narrowed request and where to go on. */
  head: { request: Requests[O]; resume: Next | null } | null;
  /** Parts may still go to the cache: off while answering the head and after a gap. */
  caching: boolean;
  covered: Window | null;
  remaining: Remaining | null;
  settledBefore: number | null;
  issues: Issue[];
  searched: string[];
  parts: number;
  cachedParts: number;
  usedMs: number;
  /** `usedMs` when the user last continued: the 20 seconds count from there. */
  budgetFrom: number;
  /** The walk went on by itself at the mark since the user last continued (`GRACE_MS`). */
  graced: boolean;
  waiting: null | 'budget' | 'stopped';
  busy: { attempt: number; retryAt: number } | null;
  busyAttempts: number;
  failure: { failure: ApiFailure; retryAt: number | null } | null;
  failAttempts: number;
  samples: Sample[];
}

export class PartsRunner<O extends PartOp, Acc> {
  private readonly clock: Clock;
  private readonly random: () => number;
  private readonly budgetMs: number;
  private q: QuestionState<O, Acc> | null = null;
  private gen = 0;
  private seq = 0;
  private inflight: { seq: number; ctrl: AbortController } | null = null;
  private timer: unknown = null;
  private dropped = 0;
  private listeners = new Set<() => void>();
  private snap: PartsSnapshot<Acc> = IDLE;

  constructor(
    private readonly spec: PartSpec<O, Acc>,
    private readonly opts: RunnerOptions,
  ) {
    this.clock = opts.clock ?? realClock;
    this.random = opts.random ?? Math.random;
    this.budgetMs = opts.budgetMs ?? BUDGET_MS;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): PartsSnapshot<Acc> => this.snap;

  /** Asks a question. The same question again is a no-op; a different one aborts the current one. */
  ask(request: Requests[O], options: { target?: number } = {}): void {
    const key = questionKey(this.spec.op, request);
    if (this.q?.key === key) return;
    this.cancel();
    this.gen++;
    const window = this.spec.window(request);
    const q: QuestionState<O, Acc> = {
      key,
      request,
      window,
      target: options.target ?? targetOf(request),
      acc: null,
      pending: request,
      head: null,
      caching: !!this.spec.narrow && !!this.opts.cache,
      covered: null,
      remaining: null,
      settledBefore: null,
      issues: [],
      searched: [],
      parts: 0,
      cachedParts: 0,
      usedMs: 0,
      budgetFrom: 0,
      graced: false,
      waiting: null,
      busy: null,
      busyAttempts: 0,
      failure: null,
      failAttempts: 0,
      samples: [],
    };
    this.q = q;
    this.useCache(q);
    if (q.pending) this.send();
    else this.emit();
  }

  /** Forgets the question: back to idle. */
  clear(): void {
    this.cancel();
    this.gen++;
    this.q = null;
    this.emit();
  }

  /** Stops loading; "continue" goes on from where it stopped. */
  stop(): void {
    const q = this.q;
    if (!q || !q.pending || (!this.inflight && !q.busy && !q.failure && this.isSatisfied(q))) return;
    this.cancel();
    q.busy = null;
    if (q.failure) q.failure.retryAt = null;
    q.waiting = 'stopped';
    this.emit();
  }

  /** Goes on after the 20-second rule or a stop, with another 20 seconds. */
  continue(): void {
    const q = this.q;
    if (!q || !q.pending || this.inflight) return;
    q.waiting = null;
    q.budgetFrom = q.usedMs;
    q.graced = false;
    this.send();
  }

  /**
   * Hands the current question's data to the caller and keeps `rest(data)` in its place, without notifying
   * (rows: `take(forgetRows)` after each part keeps the runner's memory to one part; the caller holds its
   * own bounded window). `null` when no data is there.
   */
  take(rest: (acc: Acc) => Acc): { key: string; data: Acc } | null {
    const q = this.q;
    if (!q || !q.acc) return null;
    const data = q.acc;
    q.acc = rest(data);
    this.snap = this.snapshot();
    return { key: q.key, data };
  }

  /** Sends the failed request again now. */
  retry(): void {
    const q = this.q;
    if (!q || !q.failure || !q.pending) return;
    this.cancel();
    q.failure = null;
    // A retry by the user grants a new series of automatic attempts.
    q.failAttempts = 0;
    this.send();
  }

  /** Rows: asks for `n` more rows than already wanted (a page by default). */
  more(n?: number): void {
    const q = this.q;
    if (!q) return;
    q.target = Math.max(q.target, q.acc ? sizeOf(q.acc) : 0) + (n ?? targetOf(q.request));
    if (!q.pending || this.inflight || q.failure || q.busy) return this.emit();
    q.waiting = null;
    q.budgetFrom = q.usedMs;
    q.graced = false;
    this.send();
  }

  dispose(): void {
    this.clear();
    this.listenRetryAll(false);
  }

  // -- internals --

  private useCache(q: QuestionState<O, Acc>): void {
    const run = this.opts.cache?.get(q.key);
    if (!run || !this.spec.narrow) return;
    let acc = this.spec.empty(q.request);
    for (const a of run.answers) acc = this.spec.add(acc, a as Answers[O]);
    for (const a of run.answers) this.noteStatus(q, (a as { status: Status }).status);
    q.acc = acc;
    q.parts = run.answers.length;
    q.cachedParts = run.answers.length;
    q.covered = { ...run.hull };
    if (run.hull.before < q.window.before) {
      const request = this.spec.narrow(q.request, { after: run.hull.before, before: q.window.before });
      q.head = { request, resume: run.next };
      q.pending = request;
      q.caching = false;
    } else {
      q.pending = run.next ? { ...q.request, next: run.next } : null;
    }
  }

  private send(): void {
    const q = this.q;
    if (!q || !q.pending) return;
    this.clearTimer();
    const seq = ++this.seq;
    const gen = this.gen;
    const ctrl = new AbortController();
    this.inflight = { seq, ctrl };
    q.busy = null;
    q.failure = null;
    this.emit();
    const started = this.clock.now();
    let call: Promise<unknown>;
    try {
      call = this.opts.transport(this.spec.op, q.pending, ctrl.signal);
    } catch (e) {
      call = Promise.reject(e);
    }
    call.then(
      (a) => this.onAnswer(gen, seq, started, a),
      (e: unknown) => this.onError(gen, seq, started, e),
    );
  }

  private current(gen: number, seq: number): QuestionState<O, Acc> | null {
    if (gen !== this.gen || this.inflight?.seq !== seq || !this.q) return null;
    this.inflight = null;
    return this.q;
  }

  private onAnswer(gen: number, seq: number, started: number, answer: unknown): void {
    const q = this.current(gen, seq);
    if (!q) {
      this.dropped++;
      return this.emit();
    }
    const took = (answer as { status?: { took_ms?: unknown } } | null)?.status?.took_ms;
    q.usedMs += typeof took === 'number' && took >= 0 ? took : this.clock.now() - started;

    if (isBusy(answer)) {
      q.busyAttempts++;
      const delay = busyDelay(answer.status.retry_after_ms, q.busyAttempts, this.random, this.opts.busyMaxMs);
      q.busy = { attempt: q.busyAttempts, retryAt: this.clock.now() + delay };
      this.timer = this.clock.setTimeout(() => this.send(), delay);
      return this.emit();
    }
    q.busyAttempts = 0;
    q.failAttempts = 0;

    const a = answer as Answers[O] & { status: Status };
    try {
      q.acc = this.spec.add(q.acc ?? this.spec.empty(q.request), a);
    } catch (e) {
      q.failure = { failure: { kind: 'drift', problems: [e instanceof Error ? e.message : String(e)] }, retryAt: null };
      return this.emit();
    }
    q.parts++;
    this.noteStatus(q, a.status);
    q.samples.push({ usedMs: q.usedMs, files: a.status.remaining?.files ?? null, coveredSeconds: span(q.covered) });

    if (q.caching && this.opts.cache) {
      const kept = this.opts.cache.offer(q.key, a);
      // Once a settled part was kept, a later part that is not kept would leave a gap in the run.
      if (!kept && a.status.covered && a.status.covered.before <= a.status.settled_before) q.caching = false;
    }

    if (a.status.complete) {
      if (q.head) {
        const resume = q.head.resume;
        q.head = null;
        q.caching = !!this.opts.cache;
        q.pending = resume ? { ...q.request, next: resume } : null;
      } else {
        q.pending = null;
      }
    } else {
      q.pending = { ...(q.head ? q.head.request : q.request), next: a.status.next };
    }

    if (!q.pending) return this.emit();
    if (this.isSatisfied(q)) return this.emit();
    if (q.usedMs - q.budgetFrom >= this.budgetMs) {
      const left = estimate(q.samples, span(this.spec.walk?.(q.request) ?? q.window));
      if (q.graced || left === null || left >= GRACE_MS) {
        q.waiting = 'budget';
        return this.emit();
      }
      q.graced = true;
      q.budgetFrom = q.usedMs - this.budgetMs + GRACE_MS;
    }
    this.send();
  }

  private onError(gen: number, seq: number, started: number, error: unknown): void {
    if (error instanceof ApiError && error.detail.kind === 'aborted') return;
    const q = this.current(gen, seq);
    if (!q) {
      this.dropped++;
      return this.emit();
    }
    q.usedMs += this.clock.now() - started;
    const failure: ApiFailure =
      error instanceof ApiError ? error.detail : { kind: 'unreachable', message: error instanceof Error ? error.message : String(error) };
    let retryAt: number | null = null;
    q.failAttempts++;
    // Transient failures retry by themselves, but not forever: after MAX_ATTEMPTS the user decides.
    if (isTransient(failure) && q.failAttempts < MAX_ATTEMPTS) {
      const delay = retryDelay(q.failAttempts, this.random, this.opts.retryBaseMs, this.opts.retryMaxMs);
      retryAt = this.clock.now() + delay;
      this.timer = this.clock.setTimeout(() => this.send(), delay);
    }
    q.failure = { failure, retryAt };
    this.emit();
  }

  private noteStatus(q: QuestionState<O, Acc>, s: Status): void {
    if (s.covered) {
      const c = s.covered;
      q.covered = q.covered
        ? { after: Math.min(q.covered.after, c.after), before: Math.max(q.covered.before, c.before) }
        : { ...c };
    }
    q.remaining = s.remaining ?? null;
    q.settledBefore = s.settled_before;
    if (s.searched) q.searched = [...new Set([...q.searched, ...s.searched])];
    if (s.issues) {
      const quiet = this.spec.quiet;
      const kept = quiet ? s.issues.filter((i) => !quiet(i)) : s.issues;
      if (kept.length > 0) q.issues = mergeIssues(q.issues, kept);
    }
  }

  private isSatisfied(q: QuestionState<O, Acc>): boolean {
    return !!(q.acc && this.spec.satisfied?.(q.acc, q.request, q.target));
  }

  private cancel(): void {
    this.clearTimer();
    if (this.inflight) {
      const { ctrl } = this.inflight;
      this.inflight = null;
      ctrl.abort();
    }
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      this.clock.clearTimeout(this.timer);
      this.timer = null;
    }
  }

  private emit(): void {
    this.snap = this.snapshot();
    this.listenRetryAll(!!this.q?.failure);
    for (const l of [...this.listeners]) l();
  }

  private unretry: (() => void) | null = null;

  /** While failed, the page's "Retry everything" (`callOutcomes().retryAll()`) retries this question. */
  private listenRetryAll(failed: boolean): void {
    if (failed && !this.unretry) this.unretry = callOutcomes().onRetry(() => this.retry());
    else if (!failed && this.unretry) {
      this.unretry();
      this.unretry = null;
    }
  }

  private snapshot(): PartsSnapshot<Acc> {
    const q = this.q;
    if (!q) return { ...IDLE, dropped: this.dropped };
    const windowSeconds = Math.max(0, q.window.before - q.window.after);
    const coveredSeconds = span(q.covered);
    return {
      key: q.key,
      state: this.stateOf(q),
      data: q.acc,
      window: q.window,
      covered: q.covered,
      coveredFraction: windowSeconds > 0 ? Math.min(1, coveredSeconds / windowSeconds) : q.pending ? 0 : 1,
      remaining: q.remaining,
      estimateMs: q.pending && !this.isSatisfied(q) ? estimate(q.samples, span(this.spec.walk?.(q.request) ?? q.window)) : null,
      usedMs: q.usedMs,
      parts: q.parts,
      cachedParts: q.cachedParts,
      issues: q.issues,
      searched: q.searched,
      settledBefore: q.settledBefore,
      hasMore: q.pending !== null,
      dropped: this.dropped,
    };
  }

  private stateOf(q: QuestionState<O, Acc>): PartState {
    if (q.failure) {
      const { failure, retryAt } = q.failure;
      return { kind: 'failed', failure, message: new ApiError(failure).message, retryAt };
    }
    if (q.busy) return { kind: 'busy', ...q.busy };
    if (q.waiting) return { kind: 'counting', waiting: q.waiting };
    if (!q.pending || (!this.inflight && this.isSatisfied(q)))
      return q.issues.length > 0 ? { kind: 'incomplete', issues: q.issues } : { kind: 'complete' };
    if (q.parts === 0) return { kind: 'loading' };
    return { kind: 'counting', waiting: null };
  }
}

function targetOf(request: unknown): number {
  const limit = (request as { limit?: unknown }).limit;
  return typeof limit === 'number' ? limit : Number.POSITIVE_INFINITY;
}

function sizeOf(acc: unknown): number {
  const { rows, taken } = acc as { rows?: unknown[]; taken?: number };
  return (Array.isArray(rows) ? rows.length : 0) + (taken ?? 0);
}

function span(w: Window | null): number {
  return w ? Math.max(0, w.before - w.after) : 0;
}

/**
 * The time left: the files still to read (`status.remaining.files`) over the files read per millisecond of
 * server time between the first answer and the last. Later calls read more files each, so the time per
 * covered range would overstate it. With one answer there is no rate yet (`null`). Only answers without
 * `remaining` fall back to the seconds covered.
 */
export function estimate(samples: readonly Sample[], windowSeconds: number): number | null {
  const last = samples[samples.length - 1];
  if (!last || last.usedMs <= 0) return null;
  if (last.files !== null) {
    if (last.files === 0) return 0;
    const first = samples[0]!;
    if (samples.length < 2 || first.files === null || first.files <= last.files || last.usedMs <= first.usedMs) return null;
    const rate = (first.files - last.files) / (last.usedMs - first.usedMs);
    return last.files / rate;
  }
  if (last.coveredSeconds <= 0) return null;
  const rate = last.coveredSeconds / last.usedMs;
  return Math.max(0, windowSeconds - last.coveredSeconds) / rate;
}

/**
 * Issues of the same kind (and key and section) add over calls. Failed and unavailable files add: each file
 * is reported by one call. `uncounted` records add exactly, but its `files` are per call and a file a walk
 * reads in two calls is in both: the largest of them is kept, a true "at least".
 *
 * Except a file whose rows could not be read (R10): every `rows` page that lost rows of it names it, so a
 * question may name it on several pages. Such issues are told by their detail ("<file>: cannot read its
 * rows: …", the first file named) and counted once per first file, at the most files a page named with it.
 */
export function mergeIssues(a: Issue[], b: Issue[]): Issue[] {
  const out = a.map((i) => ({ ...i }));
  const sameAs = (x: Issue, y: Issue) =>
    x.kind === y.kind && ('key' in x ? x.key : null) === ('key' in y ? y.key : null) && ('section' in x ? x.section : null) === ('section' in y ? y.section : null);
  for (const issue of b) {
    const same = out.find((x) => sameAs(x, issue));
    if (!same) {
      out.push({ ...issue });
      continue;
    }
    if (same.kind === 'uncounted' && issue.kind === 'uncounted') {
      same.records += issue.records;
      same.files = Math.max(same.files, issue.files);
    } else if (same.kind === 'source_failed' && issue.kind === 'source_failed' && (namesRows(same) || namesRows(issue))) {
      const x = splitFailed(same);
      const y = splitFailed(issue);
      const rowsFiles = { ...x.rowsFiles };
      for (const [name, n] of Object.entries(y.rowsFiles ?? {})) rowsFiles[name] = Math.max(rowsFiles[name] ?? 0, n);
      const walkFiles = (x.walkFiles ?? 0) + (y.walkFiles ?? 0);
      let files = walkFiles;
      for (const n of Object.values(rowsFiles)) files += n;
      Object.assign(same, { files, walkFiles, rowsFiles });
    } else if ('files' in same && 'files' in issue) same.files += issue.files;
  }
  return out;
}

const ROWS_FAILED = /^`?([^`]+?)`?: cannot read its rows/;

function namesRows(i: Extract<Issue, { kind: 'source_failed' }>): boolean {
  return Object.keys(i.rowsFiles ?? {}).length > 0 || (i.detail !== undefined && ROWS_FAILED.test(i.detail));
}

/** A `source_failed` issue with its files told apart: a walk's (each named once) and pages' lost rows. */
function splitFailed(i: Extract<Issue, { kind: 'source_failed' }>): Extract<Issue, { kind: 'source_failed' }> {
  if (i.walkFiles !== undefined || i.rowsFiles !== undefined) return { ...i };
  const m = i.detail ? ROWS_FAILED.exec(i.detail) : null;
  return m ? { ...i, walkFiles: 0, rowsFiles: { [m[1]!]: i.files } } : { ...i, walkFiles: i.files, rowsFiles: {} };
}
