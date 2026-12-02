// The wire of the `otel-logs` Function's operations (design section 2), hand-written.
// This file is the one source of these types for the page.

/** Whole seconds since the epoch. Windows are `[after, before)`. */
export type Seconds = number;

/** Nanoseconds since the epoch as a decimal string: a JS number cannot hold them. */
export type NanosText = string;

/**
 * A field and one of its values. Values are strings everywhere on the wire (the kinds of a field come from
 * `fields`). A field with several values arrives as several pairs.
 */
export type Pair = [key: string, value: string];

export interface Window {
  after: Seconds;
  before: Seconds;
}

// ---------------------------------------------------------------------------
// The query (2.1)

export const SET_OPS = ['in', 'not_in'] as const;
export const VALUE_OPS = ['contains', 'regex', 'gt', 'gte', 'lt', 'lte'] as const;
export const OPS = [...SET_OPS, ...VALUE_OPS] as const;

export type SetOp = (typeof SET_OPS)[number];
export type ValueOp = (typeof VALUE_OPS)[number];
export type Op = (typeof OPS)[number];

/** `null` in `values` means "no value". */
export interface SetCondition {
  key: string;
  op: SetOp;
  values: (string | null)[];
}

export interface ValueCondition {
  key: string;
  op: ValueOp;
  value: string;
}

export type Condition = SetCondition | ValueCondition;

export interface TextQuery {
  value: string;
  match: 'contains' | 'equals';
  scope: 'body' | 'all';
}

export interface Query extends Window {
  tenant?: string;
  where: Condition[];
  text?: TextQuery;
}

/**
 * Opaque: to continue any operation, send the same request with the answer's `next` and change nothing
 * else. It holds `v` and whatever the plugin needs (`op`, `query`, `at`, `after`, `before`, `files`); the
 * page never reads or builds those.
 */
export type Next = { readonly v: number; readonly [key: string]: unknown };

// ---------------------------------------------------------------------------
// What every answer carries (2.2)

/** The plugin always sends `detail` where the type has one: the first reason, with "(and N more)". */
export type Issue =
  | {
      kind: 'source_failed';
      files: number;
      detail?: string;
      /** Page-side, set by `mergeIssues`: the files of a walk's failures, each named by one call. */
      walkFiles?: number;
      /** Page-side, set by `mergeIssues`: files whose rows could not be read, by the first file a page named. */
      rowsFiles?: Record<string, number>;
    }
  /**
   * `stats`: records of files in which `key` has too many values to count, for one section (the timeline's
   * `by`, or a `values` key: the same key may be both, counted under different conditions). `records` add
   * exactly over calls; `files` are the call's, so a file a walk reads in two calls counts in both.
   */
  | { kind: 'uncounted'; key: string; records: number; files: number; section: 'timeline' | 'values' }
  /** `files` is 0 when the list of remote files itself could not be read (R3). */
  | { kind: 'remote_unavailable'; files: number; detail?: string }
  | { kind: 'budget'; detail?: string }
  /** `rows`: the anchor's file is gone (retention); the page continued from the anchor's place. */
  | { kind: 'anchor_gone'; detail?: string }
  /**
   * `record` (R11): the record takes `bytes` as JSON, more than an answer may take even with every value cut.
   * Asking again gives the same answer.
   */
  | { kind: 'too_large'; bytes: number; detail?: string };

export const ISSUE_KINDS = ['source_failed', 'uncounted', 'remote_unavailable', 'budget', 'anchor_gone', 'too_large'] as const;
export type IssueKind = Issue['kind'];

export interface Remaining {
  files: number;
  bytes: number;
}

/**
 * The plugin sends every member but `next` on every answer (R3), and `validate.ts` holds it to that. The
 * optional ones stay optional here so that the page reads stand-ins built by tests and by the coordinator.
 */
export interface Status {
  complete: boolean;
  /** The part of the window this answer is exact for. */
  covered?: Window;
  /** Present exactly when `complete` is false. */
  next?: Next;
  remaining?: Remaining;
  /** The server's wall time for the call; the 20-second rule and the estimate count it. */
  took_ms?: number;
  settled_before: Seconds;
  searched?: string[];
  issues?: Issue[];
}

export interface BusyAnswer {
  status: { busy: true; retry_after_ms: number };
}

/** The body of an HTTP 400 answer. `at` points to the part of the request that is wrong. */
export interface ErrorBody {
  error: { code: string; message: string; at?: string };
}

// ---------------------------------------------------------------------------
// The levels (2.5)

export const LEVELS = ['trace', 'debug', 'info', 'warn', 'error', 'fatal'] as const;
export type RecognisedLevel = (typeof LEVELS)[number];
/** `null` is a record with neither `severity_number` nor `severity_text`. */
export type Level = RecognisedLevel | 'unknown' | null;

// ---------------------------------------------------------------------------
// rows (2.3)

export type Direction = 'backward' | 'forward';

/**
 * A place in the order of rows (`inclusive` defaults to false):
 * - `id`: the place of that identity (even when its record is gone); the anchor row is on the page only with
 *   `inclusive`.
 * - `time: t`: the place before the rows of instant `t`: backward takes `< t`, forward `>= t`. With
 *   `inclusive` the place is after them: backward `<= t`, forward `> t`.
 * A backward and a forward page from one time anchor with the same `inclusive` split the rows exactly; from
 * one id anchor they do with `inclusive` on one of the two.
 */
export type Anchor = ({ id: string } | { time: NanosText }) & { inclusive?: boolean };

export interface RowsRequest {
  op: 'rows';
  query: Query;
  limit: number;
  direction: Direction;
  anchor?: Anchor;
  max_bytes?: number;
  next?: Next;
}

/** `observed` when the time is the observed time; `record` otherwise. */
export type TimeSource = 'record' | 'observed';

export interface Row {
  id: string;
  t: NanosText;
  t_source: TimeSource;
  /** Index into the answer's `resources`. */
  resource: number;
  /** Index into the answer's `scopes`. */
  scope: number;
  severity_text?: string;
  /** As stored: text (`"17"`). */
  severity_number?: string;
  level: Level;
  /** Lower-case hex; left out when unset. */
  trace_id?: string;
  span_id?: string;
  /** Left out when unset. */
  observed?: NanosText;
  event_name?: string;
  /** Left out when 0. */
  flags?: number;
  /** Present when the body is text; a map body arrives as `body.<path>` pairs in `fields`. */
  body?: string;
  fields: Pair[];
  /** Values cut at 16 KiB: the key and the full length in bytes. */
  cut?: [key: string, length: number][];
}

/** Resource attributes as pairs with their own keys (`service.name`, not the full path). */
export type Resource = Pair[];

/** A scope as resolved for the page: a missing name or version is `''` (the wire's `null`). */
export interface Scope {
  name: string;
  version: string;
  attributes: Pair[];
}

/** A scope on the wire: a missing name or version is `null`. */
export interface ScopeWire {
  name: string | null;
  version: string | null;
  attributes: Pair[];
}

/** The scope the page holds for one on the wire. */
export function scopeOf(s: ScopeWire | Scope): Scope {
  return { name: s.name ?? '', version: s.version ?? '', attributes: s.attributes };
}

/**
 * Rows are in page order: newest first for a backward page, oldest first for a forward page. `scopes` are
 * as the client hands them on: the wire's `null` name or version is already `''` (`scopeOf`).
 */
export interface RowsAnswer {
  rows: Row[];
  resources: Resource[];
  scopes: Scope[];
  status: Status;
}

// ---------------------------------------------------------------------------
// stats (2.4), as the plugin built it (R5)

export interface TimelineRequest {
  step: Seconds;
  /** Defaults to 0 on the plugin; the page always sends it. */
  origin: Seconds;
  /** A stored field or `level`. */
  by?: string;
}

/** Buckets a timeline with `by` may have over the window (R10); without `by`, 10,000. More is refused. */
export const BY_BUCKETS_MAX = 2000;
/** Conditions one `where` may hold (R10); more is refused (`out_of_range` at `/query/where`). */
export const CONDITIONS_MAX = 64;

/**
 * At least one of `timeline` and `values`; at most 10,000 buckets over the window (2,000 with `by`) and 32
 * value keys. To continue, send the same request with the answer's `next`.
 */
export interface StatsRequest {
  op: 'stats';
  query: Query;
  timeline?: TimelineRequest;
  values?: { key: string }[];
  next?: Next;
}

/** A value of a field and its count; `null` is "no value". */
export type Count = [value: string | null, count: number];

/**
 * The matches of one slot of the grid, within one call. A slot is `floor((start − origin) / step)`: add
 * pieces by slot, never by `start`.
 */
export interface Bucket {
  /** The slot's start `origin + k·step`, clipped to the call's covered part: a slot two calls share arrives in two pieces. */
  start: Seconds;
  /** The slot's end, clipped the same way. */
  end: Seconds;
  /** Matches in the piece, whatever the breakdown. */
  count: number;
  /**
   * On every bucket when `timeline.by` is asked (it may be empty): the listed values with a match here, in
   * the call's listing order (most matches in the call, then by value), then `[null, n]` for records without
   * the field. A record with several values counts under each. The wire sends positions into the answer's
   * `series` (`BucketWire`); the client resolves them to the names here (`statsFromWire`).
   */
  by?: Count[];
  /** On every bucket of a call (even 0) in which some file could not count `by`: those records. */
  uncounted?: number;
  /**
   * On every bucket of a call (even 0) in which `by` had more than 200 values: the counts of the values not
   * listed. A value listed in one call may be unlisted in another.
   */
  unlisted?: number;
}

export interface TimelineAnswer {
  step: Seconds;
  origin: Seconds;
  by?: string;
  /** Only slots with matches, in time order. */
  buckets: Bucket[];
  /**
   * Series names that are only the first 256 bytes of longer values (R10): every value starting with the text
   * is counted under it, so it is not a value of any record and must never go into an `in` condition. Absent
   * when none.
   */
  cut?: string[];
}

/** The values of a key in one call: counted under the query without the key's own conditions. */
export interface CountedValues {
  key: string;
  countable: true;
  /**
   * Matches of the query without the conditions on this key, the records of files that could not count it
   * included (they are in the `uncounted` issue of section `values`).
   */
  matches: number;
  /** Of those, records without the key, in files that counted it. */
  null: number;
  /** Most matches first, then by value; at most 1,000 per call. */
  values: Count[];
  /** The call had more than 1,000 values, or the list reached its byte budget (R10): the rarest are not listed. */
  truncated: boolean;
  /** Values that are only the first 256 bytes of longer values (as `TimelineAnswer.cut`). Absent when none. */
  cut?: string[];
}

/** No file of the call with a match could count the key. */
export interface UncountableValues {
  key: string;
  countable: false;
  /** The most distinct values one such file holds (over the whole file). */
  distinct_at_least: number;
}

export type ValuesAnswer = CountedValues | UncountableValues;

export interface StatsAnswer {
  timeline?: TimelineAnswer;
  values?: ValuesAnswer[];
  status: Status;
}

// The `stats` answer as the plugin sends it (R10): series names once, buckets by position, cut marks as
// positions. The client turns it into `StatsAnswer` (`statsFromWire`), so that parts merge by name: positions
// differ between parts.

export interface BucketWire extends Omit<Bucket, 'by'> {
  /** `[position in series, count]`, in the order of `series`. */
  by?: [position: number, count: number][];
}

export interface TimelineWire {
  step: Seconds;
  origin: Seconds;
  by?: string;
  /** Present exactly when `by` is asked: the listed values (at most 200), then `null` when some bucket holds records without the field. */
  series?: (string | null)[];
  /** Positions in `series` of cut texts; absent when none. */
  cut?: number[];
  buckets: BucketWire[];
}

export interface CountedValuesWire extends Omit<CountedValues, 'cut'> {
  /** Positions in `values` of cut texts; absent when none. */
  cut?: number[];
}

export interface StatsWireAnswer {
  timeline?: TimelineWire;
  values?: (CountedValuesWire | UncountableValues)[];
  status: Status;
}

/** The page's form of a `stats` answer: series resolved by name, cut marks as texts. A busy answer passes. */
export function statsFromWire(answer: StatsWireAnswer): StatsAnswer {
  const out: StatsAnswer = { status: answer.status };
  const t = answer.timeline;
  if (t) {
    // Drift is reported by the validator and the answer still used: read what has the expected form.
    const series = Array.isArray(t.series) ? t.series : [];
    const buckets: Bucket[] = [];
    for (const b of Array.isArray(t.buckets) ? t.buckets : []) {
      const { by, ...rest } = b;
      if (!Array.isArray(by)) {
        buckets.push(rest);
        continue;
      }
      const named: Count[] = [];
      for (const entry of by) {
        const name = Array.isArray(entry) ? series[entry[0]] : undefined;
        // A position outside `series` is drift (the validator says so); its count is dropped, not misnamed.
        if (name !== undefined) named.push([name, entry[1]]);
      }
      buckets.push({ ...rest, by: named });
    }
    const timeline: TimelineAnswer = { step: t.step, origin: t.origin, buckets };
    if (t.by !== undefined) timeline.by = t.by;
    const cut = cutTexts(series, t.cut);
    if (cut) timeline.cut = cut;
    out.timeline = timeline;
  }
  if (Array.isArray(answer.values)) {
    out.values = answer.values.map((v) => {
      if (!v.countable || !Array.isArray(v.values)) return v as ValuesAnswer;
      const { cut: positions, ...rest } = v;
      const cut = cutTexts(v.values.map((x) => x[0]), positions);
      return cut ? { ...rest, cut } : rest;
    });
  }
  return out;
}

function cutTexts(names: readonly (string | null)[], positions: readonly number[] | undefined): string[] | undefined {
  if (!positions || positions.length === 0) return undefined;
  const out: string[] = [];
  for (const i of positions) {
    const name = names[i];
    if (typeof name === 'string' && !out.includes(name)) out.push(name);
  }
  return out.length > 0 ? out : undefined;
}

// ---------------------------------------------------------------------------
// fields and suggest (2.6)

/** The words of `otel-traces`; a field seen only in a write-ahead tail has no kinds yet. */
export type ValueKind = 'null' | 'bool' | 'int' | 'double' | 'str' | 'bytes' | 'empty_kvlist' | 'empty_array';
/** The highest class of the field among the files read. */
export type Cardinality = 'low' | 'mid' | 'high';

/** `where` takes only `in`/`not_in` on the service name and namespace; `limit` 1 to 50,000 (default 1,000). */
export interface FieldsRequest {
  op: 'fields';
  after: Seconds;
  before: Seconds;
  tenant?: string;
  where?: Condition[];
  term?: string;
  limit: number;
  next?: Next;
}

export interface FieldInfo {
  key: string;
  kinds: ValueKind[];
  class: Cardinality;
  /** In how many services' files the field appears. */
  services: number;
}

export interface FieldsAnswer {
  /** Sorted by `services` (descending), then `key`. */
  fields: FieldInfo[];
  /** Services in the files read. */
  services: number;
  /** Names matching `term` before `limit`. */
  matched: number;
  /**
   * Fewer names are listed than matched (R11): `limit`, the answer's byte budget, or a name over 1,024 bytes
   * (never listed, so a listed name is never cut).
   */
  truncated: boolean;
  status: Status;
}

/** Keys the plugin refuses to complete (400 `key_not_allowed`): the page never asks `suggest` for them. */
export const NO_COMPLETION_KEYS: readonly string[] = ['trace_id', 'span_id'];

/**
 * A stored field or `level`; `limit` 1 to 200 (default 50); `term` matches values that contain it, case
 * ignored (empty lists every value; the plugin also takes it absent, the page always sends it). The plugin
 * answers `level` from the fixed list without reading files. To continue, send the same request with the
 * answer's `next`.
 */
export interface SuggestRequest {
  op: 'suggest';
  after: Seconds;
  before: Seconds;
  tenant?: string;
  key: string;
  term: string;
  limit: number;
  next?: Next;
}

/**
 * One call's values (R6): values of newer files first, then by bytes, each once. Values come from whole
 * files, so a value may belong to a record just outside the window.
 */
export interface SuggestAnswer {
  values: string[];
  /**
   * The list is full for the whole window (`limit` values held and more match): asking further changes
   * nothing. It comes with `complete: true` and no `next`.
   */
  truncated: boolean;
  /** Indices into `values` of entries that are only the first 256 bytes of longer values. Present when not empty. */
  cut?: number[];
  /** `searched` is always empty; a part stopped by the call's deadline carries a `budget` issue and `next`. */
  status: Status;
}

// ---------------------------------------------------------------------------
// record (2.7), as the plugin built it (R6)

export interface RecordRequest {
  op: 'record';
  id: string;
  tenant?: string;
}

/**
 * The row with its resource and scope; the row's `resource` and `scope` indices are 0. No `status`: the answer
 * is about one record. The row is whole (a body can be megabytes) unless its answer would pass 8 MiB (R11):
 * then every value (the record's, its resource's and its scope's) is cut at one length and `record.cut` names
 * each with its full length (`resource.attributes.<k>`, `scope.name`, `scope.version`, `scope.attributes.<k>`
 * for the resource's and the scope's). `record` is the last source: a cut value cannot be had whole.
 */
export interface RecordFound {
  record: Row;
  resource: Resource;
  scope: Scope;
}

/** The file is not held any more (retention, another tenant), or holds no row of that time and rank. */
export interface RecordGone {
  gone: true;
}

/**
 * Not answered: the file exists and cannot be read now (`source_failed`, `remote_unavailable`: not gone; a
 * retry makes sense), or the record is too large to answer (`too_large`: a retry gives the same).
 */
export interface RecordUnreadable {
  issues: Issue[];
}

export type RecordAnswer = RecordFound | RecordGone | RecordUnreadable;

// ---------------------------------------------------------------------------
// Operations

export interface Requests {
  rows: RowsRequest;
  stats: StatsRequest;
  fields: FieldsRequest;
  suggest: SuggestRequest;
  record: RecordRequest;
}

export interface Answers {
  rows: RowsAnswer;
  stats: StatsAnswer;
  fields: FieldsAnswer;
  suggest: SuggestAnswer;
  record: RecordAnswer;
}

export type OpName = keyof Requests;
export const OP_NAMES: readonly OpName[] = ['rows', 'stats', 'fields', 'suggest', 'record'];

export function isBusy(answer: unknown): answer is BusyAnswer {
  if (typeof answer !== 'object' || answer === null) return false;
  const status = (answer as { status?: unknown }).status;
  return typeof status === 'object' && status !== null && (status as { busy?: unknown }).busy === true;
}

export function isUnreadable(answer: RecordAnswer): answer is RecordUnreadable {
  return 'issues' in answer && !('record' in answer);
}

/** The record is gone (not held any more); an unreadable record is not gone (`isUnreadable`). */
export function isGone(answer: RecordAnswer): answer is RecordGone {
  return 'gone' in answer && answer.gone;
}

// ---------------------------------------------------------------------------
// Nanoseconds: strings on the wire, BigInt in the page.

const NANOS_RE = /^-?\d{1,30}$/;
const NS_PER_MS = 1_000_000n;
const NS_PER_S = 1_000_000_000n;

export function isNanosText(s: unknown): s is NanosText {
  return typeof s === 'string' && NANOS_RE.test(s);
}

export function parseNanos(s: NanosText): bigint {
  if (!NANOS_RE.test(s)) throw new Error(`not a nanosecond time: ${JSON.stringify(s)}`);
  return BigInt(s);
}

export function nanosText(ns: bigint): NanosText {
  return ns.toString();
}

/** Floor division, so that times before the epoch still land in the right millisecond. */
function floorDiv(a: bigint, b: bigint): bigint {
  const q = a / b;
  return a % b !== 0n && a < 0n !== b < 0n ? q - 1n : q;
}

export function nanosToMillis(ns: bigint): number {
  return Number(floorDiv(ns, NS_PER_MS));
}

export function nanosToSeconds(ns: bigint): Seconds {
  return Number(floorDiv(ns, NS_PER_S));
}

export function millisToNanos(ms: number): bigint {
  return BigInt(Math.floor(ms)) * NS_PER_MS;
}

export function secondsToNanos(s: Seconds): bigint {
  return BigInt(Math.floor(s)) * NS_PER_S;
}

/** The nanoseconds within the millisecond: 0 to 999,999. */
export function subMillisNanos(ns: bigint): number {
  return Number(ns - floorDiv(ns, NS_PER_MS) * NS_PER_MS);
}

export function compareNanos(a: bigint, b: bigint): -1 | 0 | 1 {
  return a < b ? -1 : a > b ? 1 : 0;
}

export function sameMillisecond(a: bigint, b: bigint): boolean {
  return floorDiv(a, NS_PER_MS) === floorDiv(b, NS_PER_MS);
}
