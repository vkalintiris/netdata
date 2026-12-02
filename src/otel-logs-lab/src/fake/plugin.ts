// The fake plugin: answers every operation of design section 2 from generated data, in parts, the way
// the design says the real plugin will. It knows nothing of HTTP; `middleware.ts` serves it.

import { LEVEL_VALUES } from '../lib/level';
import type {
  Bucket,
  Count,
  FieldInfo,
  FieldsAnswer,
  Issue,
  RecordAnswer,
  Resource,
  Row,
  RowsAnswer,
  Scope,
  ScopeWire,
  BucketWire,
  CountedValuesWire,
  StatsAnswer,
  StatsWireAnswer,
  Status,
  TimelineWire,
  UncountableValues,
  SuggestAnswer,
  ValueKind,
  ValuesAnswer,
} from '../api/wire';
import { BY_BUCKETS_MAX, CONDITIONS_MAX } from '../api/wire';
import { NS_PER_S, dataset, hugeBody, parseId, type Block, type DataName, type Dataset, type FakeRecord } from './data';
import { BadRequest, compileQuery, fieldMap, matches, type Compiled } from './match';
import { isQueryKey } from '../lib/fieldpath';
import { stableStringify } from '../api/parts';

import { FAIL_KINDS, SCENARIOS, type FailKind, type Scenario } from './headers';

export { FAIL_KINDS, SCENARIOS, type FailKind, type Scenario };

export interface FakeContext {
  scenario: Scenario;
  seed: number;
  nowMs: number;
  fail?: FailKind;
  /** Tests: the files a `suggest` call reads before its deadline passes (`SUGGEST_FILES` by default). */
  suggestFiles?: number;
}

export interface FakeReply {
  status: number;
  body: string;
  headers?: Record<string, string>;
  /** The middleware closes the connection without an answer. */
  drop?: boolean;
  /** How long the middleware waits before answering: the time a call works. */
  delayMs: number;
}

/** Above this many distinct values in a file, a field has "many" values (the real plugin: 1,000). */
export const MANY = 32;
/** Value keys one `stats` request may ask (the plugin's limit). */
export const MAX_VALUE_KEYS = 32;
/** Values of `timeline.by` one call lists (the plugin's limit); records of other values are `unlisted`. */
export const BY_VALUES = 200;
/** Values per key in one part (2.4). */
export const VALUES_CAP = 1000;
/** The ingest's acceptance age: records may still arrive this long after their time. */
export const ACCEPTANCE_SECONDS = 86_400;
/** The length `record` cuts the values of a `cut-record` at (the plugin's is what fits 8 MiB). */
const RECORD_CUT_AT = 64 * 1024;
/** A cut value keeps this many characters (2.3: 16 KiB). */
export const CUT_AT = 16 * 1024;
/** Files a `stats` call takes at first; the count doubles per part, as if each call ran fast. */
const FIRST_FILES = 40;
const MAX_FILES = 640;
/** Files a `rows` call may open before it answers with what it found. */
const ROWS_FILES = 400;
/** Files a `suggest` call reads before its deadline passes, as if each took about 1 ms. */
export const SUGGEST_FILES = 300;
/** The plugin's deadline of a `suggest` call: a part stopped by it took this long. */
const SUGGEST_DEADLINE_MS = 250;
/** Suggested values longer than this are listed cut, at a character boundary (R6). */
export const DISPLAY_MAX_BYTES = 256;
/** Files one `fields` call reads before its budget (the plugin's walk stops at a time budget). */
const FIELDS_FILES = 1200;

export function dataOf(scenario: Scenario): DataName {
  if (scenario === 'live-slow') return 'live';
  if (scenario === 'unreadable-rows') return 'small';
  return scenario === 'small' || scenario === 'wide' || scenario === 'empty' || scenario === 'long' || scenario === 'live' || scenario === 'old' ? scenario : 'default';
}

// ---------------------------------------------------------------------------
// Files

/** A file as one call sees it: its records that have arrived and fall inside the bounds asked. */
interface FileView {
  block: Block;
  recs: FakeRecord[];
}

const lastArrivals = new WeakMap<Block, number>();

/** When a file's last record arrives (ms): from then on its visible records no longer depend on the clock. */
function lastArrival(block: Block): number {
  let at = lastArrivals.get(block);
  if (at === undefined) {
    at = Number.NEGATIVE_INFINITY;
    for (const r of block.records) if (r.arrivalMs > at) at = r.arrivalMs;
    lastArrivals.set(block, at);
  }
  return at;
}

/** Files with records visible at `nowMs` in `[afterSec, beforeSec)`, optionally of some services only. */
function files(ds: Dataset, nowMs: number, afterSec: number, beforeSec: number, svcs?: Set<number>): FileView[] {
  const { first, last } = ds.hours(nowMs);
  const h0 = Math.max(first, Math.floor(afterSec / 3600));
  const h1 = Math.min(last, Math.floor((beforeSec - 1) / 3600));
  const out: FileView[] = [];
  for (let h = h0; h <= h1; h++) {
    for (let svc = 0; svc < ds.services.length; svc++) {
      if (svcs && !svcs.has(svc)) continue;
      const block = ds.block(svc, h);
      const rs = block.records;
      // A whole file inside the bounds, every record arrived, is shared as it is: callers only read it.
      const whole = rs.length > 0 && rs[0]!.tSec >= afterSec && rs[rs.length - 1]!.tSec < beforeSec && lastArrival(block) <= nowMs;
      const recs = whole ? rs : rs.filter((r) => r.arrivalMs <= nowMs && r.tSec >= afterSec && r.tSec < beforeSec);
      if (recs.length > 0) out.push({ block, recs });
    }
  }
  return out;
}

interface KeyInfo {
  kinds: Set<ValueKind>;
  distinct: Set<string>;
}

const blockKeys = new WeakMap<Block, Map<string, KeyInfo>>();

/** Per key of a file: the kinds of its values and its distinct values. */
function keysOf(ds: Dataset, block: Block): Map<string, KeyInfo> {
  let m = blockKeys.get(block);
  if (m) return m;
  m = new Map();
  const add = (k: string, v: string | number | boolean) => {
    let info = m!.get(k);
    if (!info) m!.set(k, (info = { kinds: new Set(), distinct: new Set() }));
    info.kinds.add(typeof v === 'boolean' ? 'bool' : typeof v === 'number' ? (Number.isInteger(v) ? 'int' : 'double') : 'str');
    info.distinct.add(String(v));
  };
  for (const r of block.records) {
    for (const [k, v] of ds.resources[r.resource]!) add(`resource.attributes.${k}`, v);
    const scope = ds.scopes[r.scope]!;
    add('scope.name', scope.name);
    if (scope.version) add('scope.version', scope.version);
    for (const [k, v] of scope.attributes) add(`scope.attributes.${k}`, v);
    if (r.severity_text !== undefined) add('severity_text', r.severity_text);
    if (r.severity_number !== undefined) add('severity_number', r.severity_number);
    if (r.level !== null) add('level', r.level);
    if (r.event_name !== undefined) add('event_name', r.event_name);
    if (r.trace_id !== undefined) add('trace_id', r.trace_id);
    if (r.span_id !== undefined) add('span_id', r.span_id);
    if (r.body !== undefined) add('body', r.body);
    for (const [k, v] of r.fields) add(k, v);
  }
  blockKeys.set(block, m);
  return m;
}

function isMany(ds: Dataset, block: Block, key: string): boolean {
  if (key === 'level') return false;
  return (keysOf(ds, block).get(key)?.distinct.size ?? 0) > MANY;
}

/** Conditions the real plugin would answer by reading rows (2.1): named in `status.searched`. */
function searchedOf(ds: Dataset, fs: FileView[], where: Compiled[], text: { match: string } | null): string[] {
  const out: string[] = [];
  if (text?.match === 'contains') out.push('text');
  for (const { cond } of where) {
    if (cond.key === 'trace_id' || cond.key === 'span_id') {
      out.push(cond.key);
      continue;
    }
    const lookup = cond.op === 'in' && cond.values.every((v) => v !== null);
    if (!lookup && fs.some((f) => isMany(ds, f.block, cond.key))) out.push(cond.key);
  }
  return out;
}

function readable(fs: FileView[]): FileView[] {
  return fs.filter((f) => !f.block.corrupt && !f.block.remote);
}

/** The time (seconds) of a file's newest, or oldest, record that has arrived and lies in `[after, before)`. */
function endOf(block: Block, nowMs: number, after: number, before: number, newest: boolean): number | null {
  let out: number | null = null;
  for (const r of block.records) {
    if (r.arrivalMs > nowMs || r.tSec < after || r.tSec >= before) continue;
    if (out === null || (newest ? r.tSec > out : r.tSec < out)) out = r.tSec;
  }
  return out;
}

/**
 * Failed files of a call, each reported once over all parts of a question: by the part whose covered range
 * holds the file's newest record in the window (its oldest, when walking forward), so summed numbers are true.
 */
function fileIssues(blocks: Block[], nowMs: number, window: { after: number; before: number }, covered: { after: number; before: number }, newest = true): Issue[] {
  let failed = 0;
  let remote = 0;
  for (const b of new Set(blocks)) {
    if (!b.corrupt && !b.remote) continue;
    const t = endOf(b, nowMs, window.after, window.before, newest);
    if (t === null || t < covered.after || t >= covered.before) continue;
    if (b.corrupt) failed++;
    else remote++;
  }
  const out: Issue[] = [];
  if (failed > 0) out.push({ kind: 'source_failed', files: failed, detail: 'simulated corruption' });
  if (remote > 0) out.push({ kind: 'remote_unavailable', files: remote, detail: 'files in remote storage are not fetched for this operation' });
  return out;
}

function settledBefore(nowMs: number): number {
  return Math.floor(nowMs / 1000) - ACCEPTANCE_SECONDS;
}

const tSecOf = (t: bigint) => Number(t / NS_PER_S);

/**
 * The texts a record's values count under (R10): each cut at 256 bytes as `suggest` cuts, once per text, so
 * values sharing a cut text are one entry. Cut texts are noted in `cut`.
 */
function shownOnce(vs: readonly string[], cut: Set<string>): string[] {
  const out = new Set<string>();
  for (const v of vs) {
    const d = displayOf(v);
    if (d.cut) cut.add(d.text);
    out.add(d.text);
  }
  return [...out];
}

/** Largest count first; ties by value, "no value" last. */
function byCount(x: Count, y: Count): number {
  if (y[1] !== x[1]) return y[1] - x[1];
  if (x[0] === y[0]) return 0;
  if (x[0] === null) return 1;
  if (y[0] === null) return -1;
  return x[0] < y[0] ? -1 : 1;
}

// ---------------------------------------------------------------------------
// `next`: opaque to the page, as the plugin's. It names its operation and the query it continues, and holds
// what the call needs: `before` (backward) or `after` (forward) in whole seconds, `at` (the last row's id),
// `files` (the next part's size).

type NextFields = { v: number; [k: string]: unknown };

function fingerprint(q: unknown): string {
  let h = 2166136261;
  for (const ch of stableStringify(q)) h = Math.imul(h ^ ch.charCodeAt(0), 16777619);
  return (h >>> 0).toString(16).padStart(8, '0');
}

/** Tests may build a continuation as the fake would; the page never does. */
export function fakeNext(op: string, q: unknown, fields: Record<string, unknown>): NextFields {
  return makeNext(op, q, fields);
}

function makeNext(op: string, q: unknown, fields: Record<string, unknown>): NextFields {
  return { v: 1, op, query: fingerprint(q), ...fields };
}

/** The continuation's fields, after checking that it continues this operation and query. */
function readNext(raw: unknown, op: string, q: unknown): NextFields | null {
  if (raw === undefined) return null;
  if (typeof raw !== 'object' || raw === null) throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
  const n = raw as NextFields;
  if (n.v !== 1 || n.op !== op || n.query !== fingerprint(q)) throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
  return n;
}

// stats

export interface StatsBody {
  op: 'stats';
  query: unknown;
  timeline?: { step: number; origin: number; by?: string };
  values?: { key: string }[];
  next?: unknown;
}

/**
 * The statistics of `fs` over the call's covered part `[pa, pb)`, as the plugin counts them (R5). With a
 * finite `cap` the listings are cut as a call's are (200 values of `by`, `cap` values per key); `truth`
 * passes no cap.
 * - Buckets: the slots with a match, each clipped to `[pa, pb)`, so a slot two calls share comes in two
 *   pieces. `by` on every bucket when asked, in the call's listing order, `[null, n]` last; `uncounted` on
 *   every bucket (even 0) when some file with a match could not count `by`; `unlisted` on every bucket (even
 *   0) when `by` had more than 200 values in the call.
 * - Values: under the query without the key's own conditions. `matches` includes the records of files that
 *   could not count the key; `null` comes only from files that counted it. Not countable when no file with
 *   a match could count it; a file without the key counts all its records as `null`.
 * - `uncounted` issues per section and key, with the call's records and files.
 */
function computeStats(
  ds: Dataset,
  nowMs: number,
  fs: FileView[],
  pa: number,
  pb: number,
  c: ReturnType<typeof compileQuery>,
  body: StatsBody,
  cap: number,
): { timeline?: StatsAnswer['timeline']; values?: ValuesAnswer[]; issues: Issue[] } {
  const issues: Issue[] = fileIssues(
    fs.map((f) => f.block),
    nowMs,
    c.query,
    { after: pa, before: pb },
  );
  const ok = readable(fs);
  const tl = body.timeline;
  const buckets = new Map<number, { count: number; by: Map<string, Count>; uncounted: number }>();
  let byUncountedRecords = 0;
  let byUncountedFiles = 0;
  // Texts of series and values that are cut at 256 bytes (R10): values sharing one are one entry.
  const cutSeries = new Set<string>();

  const keys = (body.values ?? []).map((v) => v.key);
  const acc = keys.map(() => ({
    matches: 0,
    none: 0,
    counts: new Map<string, number>(),
    cut: new Set<string>(),
    uncountedRecords: 0,
    uncountedFiles: 0,
    filesSeen: 0,
    manyFiles: 0,
    distinct: 0,
  }));

  for (const f of ok) {
    const byMany = tl?.by ? isMany(ds, f.block, tl.by) : false;
    let byUncountedHere = 0;
    const seen = keys.map(() => 0);
    const many = keys.map((k) => isMany(ds, f.block, k));
    for (const r of f.recs) {
      if (r.tSec < pa || r.tSec >= pb) continue;
      const m = fieldMap(ds, r);
      if (tl && matches(ds, r, c.where, c.text)) {
        const slot = Math.floor((r.tSec - tl.origin) / tl.step);
        let b = buckets.get(slot);
        if (!b) buckets.set(slot, (b = { count: 0, by: new Map(), uncounted: 0 }));
        b.count++;
        if (tl.by) {
          if (byMany) {
            b.uncounted++;
            byUncountedHere++;
          } else {
            // A record with several values of the field counts under each of them, once per cut text.
            const vs = m.get(tl.by);
            for (const v of vs ? shownOnce(vs, cutSeries) : [null]) {
              const k = v === null ? '\u0000' : v;
              const prev = b.by.get(k);
              b.by.set(k, [v, (prev?.[1] ?? 0) + 1]);
            }
          }
        }
      }
      keys.forEach((key, i) => {
        if (!matches(ds, r, c.where, c.text, key)) return;
        const a = acc[i]!;
        a.matches++;
        seen[i]!++;
        if (many[i]) return void a.uncountedRecords++;
        const vs = m.get(key);
        if (!vs) return void a.none++;
        for (const v of shownOnce(vs, a.cut)) a.counts.set(v, (a.counts.get(v) ?? 0) + 1);
      });
    }
    if (byUncountedHere > 0) {
      byUncountedRecords += byUncountedHere;
      byUncountedFiles++;
    }
    keys.forEach((key, i) => {
      if (seen[i] === 0) return;
      const a = acc[i]!;
      a.filesSeen++;
      if (many[i]) {
        a.manyFiles++;
        a.uncountedFiles++;
        a.distinct = Math.max(a.distinct, keysOf(ds, f.block).get(key)?.distinct.size ?? 0);
      }
    });
  }

  const out: { timeline?: StatsAnswer['timeline']; values?: ValuesAnswer[]; issues: Issue[] } = { issues };
  if (tl) {
    // The call's listing: values by their matches in the call, then by value; at most BY_VALUES are listed
    // and the rest are `unlisted`. "No value" is never cut and comes last.
    const totals = new Map<string, Count>();
    for (const b of buckets.values())
      for (const [k, n] of b.by) if (n[0] !== null) totals.set(k, [n[0], (totals.get(k)?.[1] ?? 0) + n[1]]);
    const order = [...totals.entries()].sort(([, x], [, y]) => byCount(x, y)).map(([k]) => k);
    const listCap = Number.isFinite(cap) ? BY_VALUES : Number.POSITIVE_INFINITY;
    const rank = new Map(order.slice(0, listCap).map((k, i) => [k, i]));
    const withUnlisted = order.length > listCap;
    const withUncounted = byUncountedFiles > 0;
    const list: Bucket[] = [...buckets.entries()]
      .sort(([a], [b]) => a - b)
      .map(([slot, b]) => {
        const start = tl.origin + slot * tl.step;
        const bucket: Bucket = { start: Math.max(start, pa), end: Math.min(start + tl.step, pb), count: b.count };
        if (tl.by) {
          let unlisted = 0;
          const by: Count[] = [];
          let none: Count | null = null;
          for (const [k, n] of b.by) {
            if (n[0] === null) none = n;
            else if (rank.has(k)) by.push(n);
            else unlisted += n[1];
          }
          by.sort((x, y) => rank.get(x[0]!)! - rank.get(y[0]!)!);
          if (none) by.push(none);
          bucket.by = by;
          if (withUncounted) bucket.uncounted = b.uncounted;
          if (withUnlisted) bucket.unlisted = unlisted;
        }
        return bucket;
      });
    out.timeline = { step: tl.step, origin: tl.origin, ...(tl.by ? { by: tl.by } : {}), buckets: list };
    if (tl.by) {
      const cut: string[] = [];
      for (const k of order.slice(0, listCap)) if (cutSeries.has(k)) cut.push(k);
      if (cut.length > 0) out.timeline.cut = cut;
    }
    if (tl.by && withUncounted) issues.push({ kind: 'uncounted', section: 'timeline', key: tl.by, records: byUncountedRecords, files: byUncountedFiles });
  }
  if (body.values) {
    out.values = keys.map((key, i): ValuesAnswer => {
      const a = acc[i]!;
      if (a.uncountedRecords > 0) issues.push({ kind: 'uncounted', section: 'values', key, records: a.uncountedRecords, files: a.uncountedFiles });
      if (a.filesSeen > 0 && a.manyFiles === a.filesSeen) return { key, countable: false, distinct_at_least: a.distinct };
      const values = [...a.counts.entries()].map(([v, n]): Count => [v, n]).sort(byCount);
      const listed = values.slice(0, cap);
      const cut: string[] = [];
      for (const [v] of listed) if (v !== null && a.cut.has(v)) cut.push(v);
      return { key, countable: true, matches: a.matches, null: a.none, values: listed, truncated: values.length > cap, ...(cut.length > 0 ? { cut } : {}) };
    });
  }
  return out;
}

function stats(ds: Dataset, ctx: FakeContext, body: StatsBody): StatsWireAnswer {
  const c = compileQuery(body.query);
  const { after, before } = c.query;
  if (!body.timeline && !body.values) throw new BadRequest('invalid_request', 'stats asks a timeline, values or both', '');
  if (body.values && body.values.length > MAX_VALUE_KEYS)
    throw new BadRequest('out_of_range', `at most ${MAX_VALUE_KEYS} value keys`, '/values');
  if (body.timeline) {
    const { step, origin } = body.timeline;
    if (!Number.isInteger(step) || step <= 0) throw new BadRequest('out_of_range', 'step must be a positive whole number of seconds', '/timeline/step');
    if (!Number.isInteger(origin)) throw new BadRequest('out_of_range', 'origin must be whole seconds', '/timeline/origin');
    if (Math.ceil((before - after) / step) > 10_000) throw new BadRequest('out_of_range', 'the window would have more than 10000 buckets of this step', '/timeline/step');
    if (body.timeline.by !== undefined && Math.ceil((before - after) / step) > BY_BUCKETS_MAX)
      throw new BadRequest('out_of_range', `with \`by\`, the window would have more than ${BY_BUCKETS_MAX} buckets of this step`, '/timeline/step');
  }
  let top = before;
  let n = FIRST_FILES;
  const nx = readNext(body.next, 'stats', body.query);
  if (nx) {
    const b = nx.before as number;
    const f = nx.files as number;
    if (!Number.isInteger(b) || b <= after || b > before || !Number.isInteger(f) || f < 1)
      throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
    top = b;
    n = f;
  }

  // Order the part's files by their newest record; take the first n; the edge is one second past the
  // newest file not taken, so the taken files hold every record in [edge, top).
  const fs = files(ds, ctx.nowMs, after, top).sort((a, b) => cmpT(b.recs[b.recs.length - 1]!.t, a.recs[a.recs.length - 1]!.t));
  let taken = Math.min(n, fs.length);
  let edge = after;
  while (taken < fs.length) {
    edge = Math.max(after, tSecOf(fs[taken]!.recs[fs[taken]!.recs.length - 1]!.t) + 1);
    if (edge < top) break;
    taken++;
    edge = after;
  }
  const part = fs.slice(0, taken);
  const rest = fs.slice(taken);
  filesRead = part.length;

  const result = computeStats(ds, ctx.nowMs, part, edge, top, c, body, VALUES_CAP);
  const complete = edge <= after;
  const status: Status = {
    complete,
    covered: { after: edge, before: top },
    remaining: { files: rest.length, bytes: rest.reduce((s, f) => s + f.block.bytes, 0) },
    settled_before: settledBefore(ctx.nowMs),
    searched: searchedOf(ds, part, c.where, c.text),
    issues: result.issues,
  };
  if (!complete) status.next = makeNext('stats', body.query, { before: edge, files: Math.min(MAX_FILES, n * 2) });
  const answer: StatsAnswer = { status };
  if (result.timeline) answer.timeline = result.timeline;
  if (result.values) answer.values = result.values;
  return statsToWire(answer);
}

/**
 * An answer in the page's form as the plugin sends it (R10): series once, in the call's listing order (most
 * matches in the answer, then by text, `null` last), buckets by position, cut marks as positions. Tests that
 * script answers use it too.
 */
export function statsToWire(a: StatsAnswer): StatsWireAnswer {
  const answer: StatsWireAnswer = { status: a.status };
  if (a.timeline) {
    const t = a.timeline;
    const tl: TimelineWire = { step: t.step, origin: t.origin, buckets: [] };
    if (t.by !== undefined) {
      const totals = new Map<string, number>();
      let none = false;
      for (const b of t.buckets)
        for (const [v, n] of b.by ?? []) {
          if (v === null) none = true;
          else totals.set(v, (totals.get(v) ?? 0) + n);
        }
      const series: (string | null)[] = [...totals.entries()].map(([v, n]): Count => [v, n]).sort(byCount).map(([v]) => v);
      if (none) series.push(null);
      const at = new Map<string | null, number>();
      for (let i = 0; i < series.length; i++) at.set(series[i]!, i);
      tl.by = t.by;
      tl.series = series;
      const cut: number[] = [];
      for (const v of t.cut ?? []) {
        const i = at.get(v);
        if (i !== undefined) cut.push(i);
      }
      if (cut.length > 0) tl.cut = cut.sort((x, y) => x - y);
      for (const b of t.buckets) {
        const by: [number, number][] = [];
        for (const [v, n] of b.by ?? []) by.push([at.get(v)!, n]);
        by.sort((x, y) => x[0] - y[0]);
        tl.buckets.push({ ...b, by });
      }
    } else tl.buckets = t.buckets as BucketWire[];
    answer.timeline = tl;
  }
  if (a.values) {
    answer.values = a.values.map((v) => {
      if (!v.countable || !v.cut) return v as CountedValuesWire | UncountableValues;
      const { cut, ...rest } = v;
      const positions: number[] = [];
      for (let i = 0; i < v.values.length; i++) if (cut.includes(v.values[i]![0]!)) positions.push(i);
      return positions.length > 0 ? { ...rest, cut: positions } : rest;
    });
  }
  return answer;
}

/** The statistics of the whole window in one pass, with no cap: what the parts must add up to. */
export function truth(ctx: FakeContext, body: StatsBody): StatsAnswer {
  const ds = dataset(dataOf(ctx.scenario), ctx.seed);
  const c = compileQuery(body.query);
  const fs = files(ds, ctx.nowMs, c.query.after, c.query.before);
  const r = computeStats(ds, ctx.nowMs, fs, c.query.after, c.query.before, c, body, Number.POSITIVE_INFINITY);
  const answer: StatsAnswer = {
    status: { complete: true, covered: { after: c.query.after, before: c.query.before }, settled_before: settledBefore(ctx.nowMs), issues: r.issues },
  };
  if (r.timeline) answer.timeline = r.timeline;
  if (r.values) answer.values = r.values;
  return answer;
}

// ---------------------------------------------------------------------------
// rows

interface RowsBody {
  op: 'rows';
  query: unknown;
  limit: number;
  direction: 'backward' | 'forward';
  anchor?: { id?: string; time?: string; inclusive?: boolean };
  max_bytes?: number;
  next?: unknown;
}

/** A position in the order of rows: time, then file (service), then rank. */
interface Pos {
  t: bigint;
  svc: number;
  rank: number;
}

const cmpT = (a: bigint, b: bigint) => (a < b ? -1 : a > b ? 1 : 0);
const cmpPos = (a: Pos, b: Pos) => cmpT(a.t, b.t) || a.svc - b.svc || a.rank - b.rank;
const ceilSec = (t: bigint) => Number((t + NS_PER_S - 1n) / NS_PER_S);

/** The fake's files are gone (retention) for a service it does not have, or an hour with no records. */
function fileGone(ds: Dataset, ctx: FakeContext, p: Pos): boolean {
  if (p.svc < 0 || p.svc >= ds.services.length) return true;
  const recs = ds.block(p.svc, Math.floor(tSecOf(p.t) / 3600)).records;
  return recs.length === 0 || recs[0]!.arrivalMs > ctx.nowMs;
}

/**
 * As the plugin's `rows` (R4): rows in page order; an anchor is a place in the order (`time`: backward `< t`,
 * forward `>= t`; with `inclusive` `<= t`, `> t`; `id`: past it, or with it under `inclusive`); `next` holds
 * the last row's id (`at`) and the whole-second edge; a continuation is the same request with `next`, and a
 * row must be past both the anchor and `at`.
 */
function rows(ds: Dataset, ctx: FakeContext, body: RowsBody): RowsAnswer {
  const c = compileQuery(body.query);
  const { after, before } = c.query;
  if (!Number.isInteger(body.limit) || body.limit < 1 || body.limit > 500) throw new BadRequest('out_of_range', 'limit is 1 to 500', '/limit');
  if (body.direction !== 'backward' && body.direction !== 'forward') throw new BadRequest('invalid_request', 'direction is backward or forward', '/direction');
  const back = body.direction === 'backward';
  const maxBytes = body.max_bytes ?? 2 * 1024 * 1024;
  const lo: Pos = { t: BigInt(after) * NS_PER_S, svc: -1, rank: -1 };
  const hi: Pos = { t: BigInt(before) * NS_PER_S, svc: -1, rank: -1 };
  const inWindow = (t: bigint) => t >= lo.t && t < hi.t;

  // Places a row must be past (exclusive), in the page's direction; the furthest along wins.
  const bounds: Pos[] = [back ? hi : lo];
  // Where the covered part starts, in whole seconds.
  let cover = back ? before : after;
  let anchorGone = false;
  const a = body.anchor;
  if (a !== undefined) {
    if (typeof a !== 'object' || a === null) throw new BadRequest('invalid_anchor', 'anchor is an object', '/anchor');
    const inclusive = a.inclusive ?? false;
    if (typeof inclusive !== 'boolean') throw new BadRequest('invalid_anchor', 'inclusive is true or false', '/anchor/inclusive');
    if (a.id !== undefined) {
      const p = parseId(a.id);
      if (!p) throw new BadRequest('invalid_anchor', 'no such row id', '/anchor/id');
      if (!inWindow(p.t)) throw new BadRequest('invalid_anchor', 'the anchor is outside the window', '/anchor/id');
      anchorGone = fileGone(ds, ctx, p);
      // With `inclusive` the place is just before the anchor row, in the page's direction.
      bounds.push(inclusive ? { ...p, rank: p.rank + (back ? 1 : -1) } : p);
      cover = back ? tSecOf(p.t) + 1 : tSecOf(p.t);
    } else if (a.time !== undefined) {
      if (!/^\d{1,25}$/.test(a.time)) throw new BadRequest('invalid_anchor', 'time is nanoseconds as a decimal string', '/anchor/time');
      const t = BigInt(a.time);
      // As the plugin: the window is `[after, before)` for anchors too (seen on `qd`: a time at `before` is refused).
      if (t < lo.t || t >= hi.t) throw new BadRequest('invalid_anchor', 'the anchor is outside the window of the query', '/anchor');
      // Before the instant's rows (`< t` backward, `>= t` forward), or after them with `inclusive`.
      bounds.push(inclusive ? { t, svc: Number.MAX_SAFE_INTEGER, rank: Number.MAX_SAFE_INTEGER } : { t, svc: -1, rank: -1 });
      cover = back ? (inclusive ? tSecOf(t) + 1 : ceilSec(t)) : tSecOf(t);
    } else throw new BadRequest('invalid_anchor', 'anchor is {id} or {time}', '/anchor');
  }
  const nx = readNext(body.next, 'rows', body.query);
  if (nx) {
    if (nx.at !== undefined) {
      const p = typeof nx.at === 'string' ? parseId(nx.at) : null;
      if (!p || !inWindow(p.t)) throw new BadRequest('invalid_next', 'next.at is not a row of this window', '/next/at');
      if (fileGone(ds, ctx, p)) anchorGone = true;
      bounds.push(p);
      cover = back ? tSecOf(p.t) + 1 : tSecOf(p.t);
    } else {
      const edge = (back ? nx.before : nx.after) as number;
      if (!Number.isInteger(edge) || edge < after || edge > before) throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
      bounds.push({ t: BigInt(edge) * NS_PER_S, svc: -1, rank: -1 });
      cover = edge;
    }
  }
  const pastAll = (p: Pos) => bounds.every((b) => (back ? cmpPos(p, b) < 0 : cmpPos(p, b) > 0));
  const inside = (p: Pos) => pastAll(p) && cmpPos(p, lo) > 0 && cmpPos(p, hi) < 0;
  // The tightest bound decides which files can hold rows.
  const start = bounds.reduce((x, b) => (back ? (cmpPos(b, x) < 0 ? b : x) : cmpPos(b, x) > 0 ? b : x));

  const span = back ? [after, Math.min(before, tSecOf(start.t) + 1)] : [Math.max(after, tSecOf(start.t)), before];
  const fs = files(ds, ctx.nowMs, span[0]!, span[1]!)
    .map((f) => ({ block: f.block, recs: f.recs.filter(inside) }))
    .filter((f) => f.recs.length > 0);
  // Newest record first when walking back; oldest first when walking forward.
  const head = (f: FileView) => (back ? f.recs[f.recs.length - 1]! : f.recs[0]!);
  fs.sort((x, y) => (back ? -1 : 1) * cmpPos(head(x), head(y)));

  const collected: FakeRecord[] = [];
  let scanned = 0;
  let emitted: FakeRecord[];
  let edge = back ? after : before;
  let reachedEnd = false;
  for (let i = 0; ; i++) {
    const done = i >= fs.length;
    // Every record past `edge` (toward the page's start) is in the files read so far.
    edge = done ? (back ? after : before) : back ? Math.max(after, tSecOf(head(fs[i]!).t) + 1) : Math.min(before, tSecOf(head(fs[i]!).t));
    collected.sort((x, y) => (back ? -1 : 1) * cmpPos(x, y));
    const ready = collected.filter((r) => (back ? r.tSec >= edge : r.tSec < edge));
    if (ready.length >= body.limit || done) {
      emitted = ready.slice(0, body.limit);
      reachedEnd = done && ready.length <= body.limit;
      break;
    }
    if (scanned >= ROWS_FILES) {
      emitted = ready;
      break;
    }
    const f = fs[i]!;
    scanned++;
    // Failed files are skipped here and reported below, once, by the call that covers their end.
    if (f.block.corrupt || f.block.remote) continue;
    for (const r of f.recs) if (matches(ds, r, c.where, c.text)) collected.push(r);
  }

  // R10: the rows of a file that cannot be read leave the page; the page still accounts for them, so `next`
  // continues past them and the page names the file.
  const lostFile = unreadableRowsOf(ds, ctx);
  const kept = lostFile ? emitted.filter((r) => !lostFile(r)) : emitted;
  const out = toRows(ds, kept, maxBytes);
  // The last identity the page accounted for: past the last row kept, the rows left out with their file.
  const ends = out.rows.length === kept.length ? emitted.length : emitted.indexOf(kept[out.rows.length - 1]!) + 1;
  const last = emitted[ends - 1];
  const lost = lostFile ? emitted.slice(0, ends).filter(lostFile) : [];
  const complete = reachedEnd && ends === emitted.length;
  const status: Status = {
    complete,
    settled_before: settledBefore(ctx.nowMs),
    searched: searchedOf(ds, fs.slice(0, scanned), c.where, c.text),
  };
  if (!complete && last) {
    // A page that ended on a row: the whole seconds on the start's side of the last row's second; that
    // second belongs to the next call, which starts after `at`.
    const lastSec = last.tSec;
    status.covered = back ? { after: lastSec + 1, before: cover } : { after: cover, before: lastSec };
    status.next = makeNext('rows', body.query, { at: last.id, ...(back ? { before: lastSec + 1 } : { after: lastSec, before }), files: scanned });
  } else if (!complete) {
    // Stopped by the budget with no row: the whole-second edge only; the request's anchor still applies.
    status.covered = back ? { after: edge, before: cover } : { after: cover, before: edge };
    status.next = makeNext('rows', body.query, { ...(back ? { before: edge } : { after: edge, before }), files: scanned });
  } else {
    status.covered = back ? { after, before: cover } : { after: cover, before };
  }
  if (status.covered!.after > status.covered!.before) status.covered = { after: status.covered!.before, before: status.covered!.before };
  const issues = fileIssues(fs.slice(0, scanned).map((f) => f.block), ctx.nowMs, c.query, status.covered!, back);
  if (lost.length > 0) {
    const names = [...new Set(lost.map((r) => `${ds.services[r.svc]!.name ?? 'unnamed'}-${r.hour}.sfst`))];
    issues.push({ kind: 'source_failed', files: names.length, detail: `${names[0]}: cannot read its rows: simulated damage${names.length > 1 ? ` (and ${names.length - 1} more)` : ''}` });
  }
  if (anchorGone)
    issues.push({ kind: 'anchor_gone', detail: "the anchor's record no longer exists (its file is gone); the page continues from its place in the order" });
  status.issues = issues;
  filesRead = scanned;
  const remainingFiles = fs.slice(scanned);
  status.remaining = { files: remainingFiles.length, bytes: remainingFiles.reduce((x, f) => x + f.block.bytes, 0) };
  return { ...out, status } as unknown as RowsAnswer;
}

/** `unreadable-rows`: the file whose rows cannot be read (the second service, the hour before the newest). */
function unreadableRowsOf(ds: Dataset, ctx: FakeContext): ((r: FakeRecord) => boolean) | null {
  if (ctx.scenario !== 'unreadable-rows') return null;
  const hour = ds.hours(ctx.nowMs).last - 1;
  return (r) => r.svc === 1 && r.hour === hour;
}

const encoder = new TextEncoder();

/** Cuts long values; returns the value to send and the full length when it was cut. */
function cutValue(v: string, at: number): [string, number | null] {
  if (v.length <= at / 4) return [v, null];
  const full = encoder.encode(v).length;
  if (full <= at) return [v, null];
  let s = v.slice(0, at);
  while (encoder.encode(s).length > at) s = s.slice(0, Math.floor(s.length * 0.9));
  return [s, full];
}

const hugeCuts = new Map<string, [string, number | null]>();

/** A `megabyte-body` record's body, cut as `cutValue` would (cached: the body is 1.5 MB). */
function hugeCut(r: FakeRecord, at: number): [string, number | null] {
  if (at === Number.POSITIVE_INFINITY) return [hugeBody(r), null];
  const k = `${r.id}:${at}`;
  let c = hugeCuts.get(k);
  if (!c) {
    c = cutValue(hugeBody(r), at);
    if (hugeCuts.size >= 16) hugeCuts.clear();
    hugeCuts.set(k, c);
  }
  return c;
}

function toRow(r: FakeRecord, resource: number, scope: number, at: number): Row {
  const row: Row = { id: r.id, t: r.t.toString(), t_source: r.t_source, resource, scope, level: r.level, fields: [] };
  const cut: [string, number][] = [];
  if (r.severity_text !== undefined) row.severity_text = r.severity_text;
  // As stored: text.
  if (r.severity_number !== undefined) row.severity_number = String(r.severity_number);
  if (r.trace_id !== undefined) row.trace_id = r.trace_id;
  if (r.span_id !== undefined) row.span_id = r.span_id;
  if (r.observed !== 0n) row.observed = r.observed.toString();
  if (r.event_name !== undefined) row.event_name = r.event_name;
  // The W3C "sampled" flag, on the records that carry a trace.
  if (r.trace_id !== undefined) row.flags = 1;
  if (r.body !== undefined) {
    const [v, full] = r.lab === 'megabyte-body' || r.lab === 'cut-record' ? hugeCut(r, at) : cutValue(r.body, at);
    row.body = v;
    if (full !== null) cut.push(['body', full]);
  }
  for (const [k, v] of r.fields) {
    // Values are strings on the wire, whatever their OTLP type.
    if (typeof v !== 'string') {
      row.fields.push([k, String(v)]);
      continue;
    }
    const [s, full] = cutValue(v, at);
    row.fields.push([k, s]);
    if (full !== null) cut.push([k, full]);
  }
  if (cut.length > 0) row.cut = cut;
  return row;
}

/** Rows with their shared resources and scopes, within the byte budget but always at least one. */
/** A scope as the plugin sends it: a missing name or version is `null`. */
function scopeWire(s: Scope): ScopeWire {
  return { name: s.name === '' ? null : s.name, version: s.version === '' ? null : s.version, attributes: s.attributes };
}

function toRows(ds: Dataset, recs: FakeRecord[], maxBytes: number): { rows: Row[]; resources: Resource[]; scopes: ScopeWire[] } {
  const resources: Resource[] = [];
  const scopes: ScopeWire[] = [];
  const resIdx = new Map<number, number>();
  const scopeIdx = new Map<number, number>();
  const rowsOut: Row[] = [];
  let bytes = 0;
  for (const r of recs) {
    const newRes = !resIdx.has(r.resource);
    const newScope = !scopeIdx.has(r.scope);
    const ri = resIdx.get(r.resource) ?? resources.length;
    const si = scopeIdx.get(r.scope) ?? scopes.length;
    let row = toRow(r, ri, si, CUT_AT);
    let size = JSON.stringify(row).length;
    if (newRes) size += JSON.stringify(ds.resources[r.resource]).length;
    if (newScope) size += JSON.stringify(scopeWire(ds.scopes[r.scope]!)).length;
    if (rowsOut.length > 0 && bytes + size > maxBytes) break;
    // A row larger than the whole budget has its values cut further.
    if (rowsOut.length === 0 && size > maxBytes) row = toRow(r, ri, si, 1024);
    if (newRes) {
      resIdx.set(r.resource, ri);
      resources.push(ds.resources[r.resource]!);
    }
    if (newScope) {
      scopeIdx.set(r.scope, si);
      scopes.push(scopeWire(ds.scopes[r.scope]!));
    }
    rowsOut.push(row);
    bytes += size;
  }
  return { rows: rowsOut, resources, scopes };
}

// ---------------------------------------------------------------------------
// fields, suggest, record

interface FieldsBody {
  op: 'fields';
  after: number;
  before: number;
  where?: unknown[];
  term?: string;
  limit: number;
  tenant?: string;
  next?: unknown;
}

function windowOf(body: { after: unknown; before: unknown }): { after: number; before: number } {
  const { after, before } = body;
  if (!Number.isInteger(after) || !Number.isInteger(before)) throw new BadRequest('invalid_window', 'after and before must be whole seconds', '/after');
  if ((after as number) >= (before as number)) throw new BadRequest('invalid_window', 'after must be before before', '/after');
  return { after: after as number, before: before as number };
}

/** The services whose files a `fields` call reads: only service conditions choose files (2.6). */
function servicesOf(ds: Dataset, where: unknown[] | undefined): Set<number> | undefined {
  if (!where || where.length === 0) return undefined;
  const c = compileQuery({ after: 0, before: 1, where }, '');
  const chosen = new Set<number>();
  ds.services.forEach((s, svc) => {
    const res = ds.resources[s.resources[0]!]!;
    const m = new Map<string, string[]>();
    for (const [k, v] of res) if (k === 'service.name' || k === 'service.namespace') m.set(`resource.attributes.${k}`, [String(v)]);
    const relevant = c.where.filter((w) => w.cond.key === 'resource.attributes.service.name' || w.cond.key === 'resource.attributes.service.namespace');
    if (relevant.every((w) => w.test(m.get(w.cond.key)))) chosen.add(svc);
  });
  return chosen;
}

function fieldsOp(ds: Dataset, ctx: FakeContext, body: FieldsBody): FieldsAnswer {
  const { after, before } = windowOf(body);
  const limit = body.limit ?? 1000;
  if (!Number.isInteger(limit) || limit < 1 || limit > 50_000) throw new BadRequest('out_of_range', 'limit is 1 to 50,000', '/limit');
  body = { ...body, limit };
  if ((body.where ?? []).length > CONDITIONS_MAX) throw new BadRequest('out_of_range', `\`where\` takes at most ${CONDITIONS_MAX} conditions`, '/where');
  // As the plugin: only `in`/`not_in` on the service name and namespace.
  (body.where ?? []).forEach((w, i) => {
    const c = w as { key?: unknown; op?: unknown };
    const serviceKey = c.key === 'resource.attributes.service.name' || c.key === 'resource.attributes.service.namespace';
    if (!serviceKey || (c.op !== 'in' && c.op !== 'not_in'))
      throw new BadRequest('condition_not_allowed', 'fields takes only in/not_in on the service name and namespace', `/where/${i}`);
  });
  // As the plugin: the files newest first, a part of them per call; the rest through `next`, with a
  // `budget` issue. Each call lists at most `limit` names of its own files.
  const fq = { after, before, tenant: body.tenant ?? null, where: body.where ?? [], term: body.term ?? null, limit };
  const nx = readNext(body.next, 'fields', fq);
  const top = nx ? (nx.before as number) : before;
  if (!Number.isInteger(top) || top <= after || top > before) throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
  const newest = new Map<Block, number>();
  for (const f of files(ds, ctx.nowMs, after, top, servicesOf(ds, body.where))) newest.set(f.block, f.recs[f.recs.length - 1]!.tSec);
  const all = [...newest.keys()].sort((a, b) => newest.get(b)! - newest.get(a)! || a.svc - b.svc || a.hour - b.hour);
  const fs = all.slice(0, FIELDS_FILES).map((block) => ({ block }));
  const rest = all.slice(FIELDS_FILES);
  const complete = rest.length === 0;
  const coveredAfter = complete ? after : newest.get(rest[0]!)! + 1;
  const issues: Issue[] = [];
  const per = new Map<string, { kinds: Set<ValueKind>; distinct: number; services: Set<number> }>();
  const services = new Set<number>();
  for (const f of fs) {
    if (f.block.remote) continue;
    services.add(f.block.svc);
    for (const [k, info] of keysOf(ds, f.block)) {
      let p = per.get(k);
      if (!p) per.set(k, (p = { kinds: new Set(), distinct: 0, services: new Set() }));
      for (const kind of info.kinds) p.kinds.add(kind);
      p.distinct = Math.max(p.distinct, info.distinct.size);
      p.services.add(f.block.svc);
    }
  }
  const remote = fs.filter((f) => f.block.remote).length;
  if (remote > 0) issues.push({ kind: 'remote_unavailable', files: remote, detail: 'files in remote storage are not fetched for this operation' });
  // The plugin matches `term` as a case-insensitive substring of the path.
  const term = body.term?.toLowerCase();
  const names: FieldInfo[] = [...per.entries()]
    .filter(([k]) => term === undefined || k.toLowerCase().includes(term))
    .map(([key, p]) => ({ key, kinds: [...p.kinds].sort(), class: classOf(p.distinct), services: p.services.size }) satisfies FieldInfo)
    .sort((a, b) => b.services - a.services || (a.key < b.key ? -1 : 1));
  const status: Status = {
    complete,
    covered: { after: coveredAfter, before: top },
    remaining: { files: rest.length, bytes: rest.reduce((x, b) => x + b.bytes, 0) },
    settled_before: settledBefore(ctx.nowMs),
    searched: [],
    issues,
  };
  if (!complete) {
    status.next = makeNext('fields', fq, { before: coveredAfter, files: FIELDS_FILES });
    issues.push({ kind: 'budget', detail: 'the walk stopped at its budget; `next` continues it' });
  }
  return { fields: names.slice(0, limit), services: services.size, matched: names.length, truncated: names.length > limit, status };
}

/** The fake's scale for the plugin's classes: "many" values (above MANY) is high. */
function classOf(distinct: number): FieldInfo['class'] {
  return distinct > MANY ? 'high' : distinct > MANY / 2 ? 'mid' : 'low';
}

interface SuggestBody {
  op: 'suggest';
  after: number;
  before: number;
  tenant?: unknown;
  key: string;
  term?: string;
  limit?: number;
  next?: unknown;
}

/** A value as the plugin lists it: whole up to 256 bytes, else its first 256 bytes at a character boundary. */
const displays = new Map<string, { text: string; cut: boolean }>();

function displayOf(v: string): { text: string; cut: boolean } {
  if (v.length <= DISPLAY_MAX_BYTES / 4) return { text: v, cut: false };
  let d = displays.get(v);
  if (!d) {
    d = cutDisplay(v);
    if (displays.size > 50_000) displays.clear();
    displays.set(v, d);
  }
  return d;
}

function cutDisplay(v: string): { text: string; cut: boolean } {
  if (encoder.encode(v).length <= DISPLAY_MAX_BYTES) return { text: v, cut: false };
  let n = 0;
  let end = 0;
  for (const ch of v) {
    const b = encoder.encode(ch).length;
    if (n + b > DISPLAY_MAX_BYTES) break;
    n += b;
    end += ch.length;
  }
  return { text: v.slice(0, end), cut: true };
}

interface ListedValue {
  lower: string;
  text: string;
  cut: boolean;
}

/** A file's distinct values per key, lowercased once: a walk of `suggest` reads the same files call after call. */
const listedValues = new WeakMap<Block, Map<string, ListedValue[]>>();

/** The distinct values of `key` in a file's records that have arrived by `nowMs`. */
function valuesOfFile(ds: Dataset, block: Block, key: string, nowMs: number): ListedValue[] {
  const all = lastArrival(block) <= nowMs;
  // A file still receiving records answers from what has arrived, which changes with the clock.
  let byKey = all ? listedValues.get(block) : undefined;
  const cached = byKey?.get(key);
  if (cached) return cached;
  const seen = new Set<string>();
  const out: ListedValue[] = [];
  for (const r of block.records) {
    if (r.arrivalMs > nowMs) continue;
    for (const v of fieldMap(ds, r).get(key) ?? []) {
      if (seen.has(v)) continue;
      seen.add(v);
      const d = displayOf(v);
      out.push({ lower: v.toLowerCase(), text: d.text, cut: d.cut });
    }
  }
  if (all) {
    if (!byKey) {
      byKey = new Map();
      listedValues.set(block, byKey);
    }
    byKey.set(key, out);
  }
  return out;
}

/**
 * As the plugin's `suggest` (R6): the files reaching into the window, newest record first; each file's values
 * whole (records outside the window included) that contain the term, case ignored, in byte order within a
 * file, each once at its newest file. The files of the newest second are always read; after them the call
 * stops at its deadline (here: `SUGGEST_FILES` files read), covering only the seconds after the file it did
 * not finish, with `next` and a `budget` issue. When `limit` values are held and another matches, the list is
 * full for the whole window: `truncated`, complete, no `next`. `trace_id` and `span_id` are refused.
 */
function suggest(ds: Dataset, ctx: FakeContext, body: SuggestBody): SuggestAnswer {
  const { after, before } = windowOf(body);
  if (typeof body.key !== 'string') throw new BadRequest('invalid_request', 'key is required', '/key');
  if (body.key === 'trace_id' || body.key === 'span_id') throw new BadRequest('key_not_allowed', `\`${body.key}\` has no completion`, '/key');
  if (body.key !== 'level' && !isQueryKey(body.key)) throw new BadRequest('unknown_key', `no such key: ${body.key}`, '/key');
  if (body.term !== undefined && typeof body.term !== 'string') throw new BadRequest('invalid_request', 'term is text', '/term');
  const termText = body.term ?? '';
  const limit = body.limit ?? 50;
  if (!Number.isInteger(limit) || limit < 1 || limit > 200) throw new BadRequest('out_of_range', 'limit is 1 to 200', '/limit');
  const term = termText.toLowerCase();
  const settled = settledBefore(ctx.nowMs);
  if (body.key === 'level') {
    const values = LEVEL_VALUES.filter((l): l is NonNullable<typeof l> => l !== null && l.includes(term));
    return { values, truncated: false, status: { complete: true, covered: { after, before }, remaining: { files: 0, bytes: 0 }, settled_before: settled, searched: [], issues: [] } };
  }

  const sq = { after, before, tenant: body.tenant ?? null, key: body.key, term: termText, limit };
  const nx = readNext(body.next, 'suggest', sq);
  const top = nx ? (nx.before as number) : before;
  if (!Number.isInteger(top) || top <= after || top > before) throw new BadRequest('invalid_next', 'next is not a continuation of this query', '/next');
  const newest = new Map<Block, number>();
  for (const f of files(ds, ctx.nowMs, after, top)) newest.set(f.block, f.recs[f.recs.length - 1]!.tSec);
  const fs = [...newest.keys()].sort((a, b) => newest.get(b)! - newest.get(a)! || a.svc - b.svc || a.hour - b.hour);
  const budget = ctx.suggestFiles ?? SUGGEST_FILES;

  const held = new Map<string, boolean>();
  let read = 0;
  let stopAt: number | null = null;
  let full = false;
  const firstSecond = fs.length > 0 ? newest.get(fs[0]!)! : null;
  for (let i = 0; i < fs.length; i++) {
    const block = fs[i]!;
    if (newest.get(block) !== firstSecond && read >= budget) {
      stopAt = i;
      break;
    }
    read++;
    if (block.corrupt || block.remote) continue;
    const mine = new Map<string, boolean>();
    for (const v of valuesOfFile(ds, block, body.key, ctx.nowMs)) {
      if (!v.lower.includes(term)) continue;
      mine.set(v.text, (mine.get(v.text) ?? false) || v.cut);
    }
    const texts = [...mine.keys()].sort();
    for (const t of texts) {
      const prev = held.get(t);
      if (prev === undefined) held.set(t, mine.get(t)!);
      else if (mine.get(t) && !prev) held.set(t, true);
    }
    if (held.size > limit) {
      full = true;
      break;
    }
  }

  const entries = [...held.entries()].slice(0, limit);
  const values = entries.map(([t]) => t);
  const cut: number[] = [];
  entries.forEach(([, c], i) => {
    if (c) cut.push(i);
  });
  const complete = full || stopAt === null;
  const coveredAfter = complete ? after : newest.get(fs[stopAt!]!)! + 1;
  const status: Status = { complete, covered: { after: coveredAfter, before: top }, settled_before: settled, searched: [] };
  // Failed files are reported by the call whose covered part holds their newest record.
  let failed = 0;
  let remote = 0;
  for (let i = 0; i < read; i++) {
    const block = fs[i]!;
    if (newest.get(block)! < coveredAfter) continue;
    if (block.corrupt) failed++;
    else if (block.remote) remote++;
  }
  const issues: Issue[] = [];
  if (failed > 0) issues.push({ kind: 'source_failed', files: failed, detail: 'simulated corruption' });
  if (remote > 0) issues.push({ kind: 'remote_unavailable', files: remote, detail: 'files in remote storage are not fetched for this operation' });
  const rest = complete ? [] : fs.slice(read);
  status.remaining = { files: rest.length, bytes: rest.reduce((x, b) => x + b.bytes, 0) };
  if (!complete) {
    status.next = makeNext('suggest', sq, { before: coveredAfter, files: read });
    issues.push({ kind: 'budget', detail: 'the walk stopped at its deadline; `next` continues it' });
  }
  status.issues = issues;
  return { values, truncated: full, ...(cut.length > 0 ? { cut } : {}), status };
}

/**
 * As the plugin's `record` (R6): the row whole with its resource and scope (indices 0); `gone` for a file
 * the fake does not have (a service it does not have, an hour outside the data or with no record) or a time
 * and rank its file has no row for; the issues for a file that exists and cannot be read (a corrupt or
 * remote-only file, or a record marked `unreadable`).
 */
function record(ds: Dataset, ctx: FakeContext, body: { id?: unknown }): RecordAnswer {
  if (typeof body.id !== 'string') throw new BadRequest('invalid_request', 'id is required', '/id');
  const p = parseId(body.id);
  if (!p) throw new BadRequest('invalid_id', '`id` is not the identity of a record', '/id');
  const hour = Math.floor(tSecOf(p.t) / 3600);
  const { first, last } = ds.hours(ctx.nowMs);
  if (hour < first || hour > last || p.svc >= ds.services.length || fileGone(ds, ctx, p)) return { gone: true };
  const block = ds.block(p.svc, hour);
  if (block.corrupt) return { issues: [{ kind: 'source_failed', files: 1, detail: 'simulated corruption' }] };
  if (block.remote) return { issues: [{ kind: 'remote_unavailable', files: 1, detail: 'the download failed' }] };
  const r = block.records.find((x) => x.t === p.t && x.rank === p.rank);
  if (!r || r.arrivalMs > ctx.nowMs) return { gone: true };
  if (r.lab === 'unreadable') return { issues: [{ kind: 'source_failed', files: 1, detail: 'simulated: the file could not be read' }] };
  if (unreadableRowsOf(ds, ctx)?.(r)) return { issues: [{ kind: 'source_failed', files: 1, detail: 'simulated: cannot read its rows' }] };
  if (r.lab === 'too-large')
    return { issues: [{ kind: 'too_large', bytes: 9_002_776, detail: 'the record takes 9002776 bytes as JSON, more than the 8388608 an answer may take even with every value cut' }] };
  // R11: a record too large to answer whole has every value cut at one length, named in `cut`.
  if (r.lab === 'cut-record') return { record: toRow(r, 0, 0, RECORD_CUT_AT), resource: ds.resources[r.resource]!, scope: scopeWire(ds.scopes[r.scope]!) as unknown as Scope };
  return { record: toRow(r, 0, 0, Number.POSITIVE_INFINITY), resource: ds.resources[r.resource]!, scope: scopeWire(ds.scopes[r.scope]!) as unknown as Scope };
}

// ---------------------------------------------------------------------------
// The entry point

const json = (status: number, body: unknown, delayMs: number): FakeReply => ({
  status,
  body: JSON.stringify(body),
  headers: { 'content-type': 'application/json' },
  delayMs,
});

/** The time the call "works" is the delay the middleware waits; the answer says so, as the plugin will. */
/** Files the last `stats` or `rows` call read, for the server time of data sets that cost per file. */
let filesRead = 0;

function timed<A extends { status: Status }>(answer: A, ms: number, perFileMs = 0): A {
  answer.status.took_ms = ms + filesRead * perFileMs;
  return answer;
}

const busyAttempts = new Map<string, number>();

export function handle(raw: unknown, ctx: FakeContext): FakeReply {
  const delayMs = ctx.scenario === 'slow' ? 1000 : ctx.scenario === 'live-slow' ? 3000 : 40;

  if (ctx.scenario === 'failing' && ctx.fail) return failure(ctx.fail, delayMs);

  // The plugin's bridge refuses a body it cannot read as a request before the plugin sees it, in the agent's
  // error shape (L3a, fixture `refusals`).
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw))
    return json(400, { status: 400, errorMessage: `Invalid request: invalid type: ${raw === null ? 'null' : Array.isArray(raw) ? 'sequence' : typeof raw}, expected struct OtelLogsRequest` }, delayMs);
  const body = raw as { op?: unknown; next?: unknown };
  if (body.op === undefined)
    return json(400, { error: { code: 'unsupported', message: 'the fake plugin answers only the new operations (op)', at: '/op' } }, delayMs);

  if (ctx.scenario === 'failing' && body.next !== undefined)
    return { status: 500, body: 'simulated failure while reading the next part', delayMs };

  if (ctx.scenario === 'busy') {
    const k = stableStringify(raw);
    const n = (busyAttempts.get(k) ?? 0) + 1;
    busyAttempts.set(k, n);
    if (busyAttempts.size > 10_000) busyAttempts.clear();
    if (n <= 2) return json(200, { status: { busy: true, retry_after_ms: 200 } }, 100);
    busyAttempts.delete(k);
  }

  const reply = answer(raw, body.op, ctx, delayMs);
  return ctx.scenario === 'drift' ? drifted(reply) : reply;
}

/** An answer that does not match the wire: an unknown member, and `status.complete` of the wrong type. */
function drifted(reply: FakeReply): FakeReply {
  if (reply.status !== 200) return reply;
  try {
    const body = JSON.parse(reply.body) as Record<string, unknown> & { status?: Record<string, unknown> };
    if (body.status?.busy) return reply;
    body.unexpected_member = true;
    if (body.status) body.status.complete = String(body.status.complete);
    return { ...reply, body: JSON.stringify(body) };
  } catch {
    return reply;
  }
}

function answer(raw: unknown, op: unknown, ctx: FakeContext, delayMs: number): FakeReply {
  const ds = dataset(dataOf(ctx.scenario), ctx.seed);
  try {
    switch (op) {
      case 'rows':
      case 'stats': {
        filesRead = 0;
        const perFile = ds.spec.perFileMs ?? 0;
        const a = timed(op === 'rows' ? rows(ds, ctx, raw as RowsBody) : stats(ds, ctx, raw as StatsBody), delayMs, perFile);
        // The page waits part of the reported time, so that a long count is seen to take time.
        return json(200, a, perFile > 0 ? Math.min(a.status.took_ms!, 1500) : delayMs);
      }
      case 'fields':
        return json(200, timed(fieldsOp(ds, ctx, raw as FieldsBody), delayMs), delayMs);
      case 'suggest': {
        const a = suggest(ds, ctx, raw as SuggestBody);
        // A part stopped by the deadline took the whole deadline; a finished one less.
        const ms = a.status.complete ? Math.min(delayMs, SUGGEST_DEADLINE_MS) : Math.max(delayMs, SUGGEST_DEADLINE_MS);
        return json(200, timed(a, ms), ms);
      }
      case 'record':
        return json(200, record(ds, ctx, raw as { id?: unknown }), delayMs);
      default:
        return json(400, { error: { code: 'unknown_op', message: `no such operation: ${String(op)}`, at: '/op' } }, delayMs);
    }
  } catch (e) {
    if (e instanceof BadRequest) return json(400, { error: { code: e.code, message: e.message, at: e.at } }, delayMs);
    throw e;
  }
}

const SSO_MESSAGE =
  'You need to be authenticated via Netdata Cloud Single-Sign-On (SSO) to access this feature. Sign-in on this dashboard, or access your Netdata via https://app.netdata.cloud.';

function failure(kind: FailKind, delayMs: number): FakeReply {
  switch (kind) {
    case 'http500':
      return { status: 500, body: 'simulated failure', delayMs };
    case 'unreachable':
      return { status: 0, body: '', drop: true, delayMs };
    // The agent answers 412 with this body both without a token and with one it does not accept (L3a); the
    // dev server's `x-lab-token` tells the two apart.
    case 'unauthorized':
      return { ...json(412, { status: 412, errorMessage: SSO_MESSAGE }, delayMs), headers: { 'content-type': 'application/json', 'x-lab-token': 'sent' } };
    case 'no_token':
      return { ...json(412, { status: 412, errorMessage: SSO_MESSAGE }, delayMs), headers: { 'content-type': 'application/json', 'x-lab-token': 'missing' } };
    case 'handler':
      return json(500, { error: 'function handler error: otel-logs: the store could not be read', status: 500 }, delayMs);
    case 'forbidden':
      return { status: 403, body: 'forbidden', delayMs };
    case 'timeout':
      return { status: 504, body: 'timeout', delayMs };
    case 'not_json':
      return { status: 200, body: '<html>not json</html>', headers: { 'content-type': 'text/html' }, delayMs };
    case 'bad_request':
      return json(400, { error: { code: 'invalid_request', message: 'simulated refusal of the first condition', at: '/query/where/0' } }, delayMs);
  }
}

