// The page's address (design 3.7): the whole state under a version number. Every parameter has one
// owner (the feature that may write it), a default (left out of the address), an encoding in which any
// character survives, and a history mode: changes of the range, conditions and text add a step to the
// browser's history; everything else replaces the current step, so "back" undoes questions, not clicks.

import type { Condition, SetOp, ValueOp, Window } from '../api/wire';
import { OPS, SET_OPS } from '../api/wire';

export const ADDRESS_VERSION = 1;

/** The features that own parameters. `lab` is the development switches of the fake plugin. */
export type Owner = 'frame' | 'time' | 'query' | 'chart' | 'fields' | 'list' | 'record' | 'live' | 'services' | 'lab';

export type HistoryMode = 'push' | 'replace';

export interface ParamSpec<T, O extends Owner = Owner> {
  owner: O;
  history: HistoryMode;
  default: T;
  /** One string per occurrence of the parameter; an empty list leaves it out. */
  encode(v: T): string[];
  /** Throws on a value it cannot read; the default is used and the problem reported. */
  decode(raw: string[]): T;
  equals?(a: T, b: T): boolean;
}

const param = <T, O extends Owner>(spec: ParamSpec<T, O>) => spec;

// ---------------------------------------------------------------------------
// Ranges

/** A relative range is "the last `seconds`" and is live unless paused; an absolute one is fixed. */
export type Range = { kind: 'relative'; seconds: number } | { kind: 'absolute'; after: number; before: number };

const UNITS: [string, number][] = [
  ['w', 604_800],
  ['d', 86_400],
  ['h', 3_600],
  ['m', 60],
  ['s', 1],
];

/** "15m", "3h", "2d": the typed form of a relative range. */
export function parseSpan(text: string): number | null {
  const m = /^\s*(\d{1,6})\s*([smhdw])\s*$/i.exec(text);
  if (!m) return null;
  const unit = UNITS.find(([u]) => u === m[2]!.toLowerCase())![1];
  const seconds = Number(m[1]) * unit;
  return seconds > 0 ? seconds : null;
}

export function formatSpan(seconds: number): string {
  for (const [u, n] of UNITS) if (seconds % n === 0) return `${seconds / n}${u}`;
  return `${seconds}s`;
}

export const PRESETS = ['5m', '15m', '1h', '2h', '6h', '24h', '7d', '30d', '90d'] as const;

export function encodeRange(r: Range): string {
  return r.kind === 'relative' ? formatSpan(r.seconds) : `${r.after}-${r.before}`;
}

export function decodeRange(s: string): Range {
  const span = parseSpan(s);
  if (span !== null) return { kind: 'relative', seconds: span };
  const m = /^(\d{1,12})-(\d{1,12})$/.exec(s);
  if (m && Number(m[1]) < Number(m[2])) return { kind: 'absolute', after: Number(m[1]), before: Number(m[2]) };
  throw new Error(`not a range: ${s}`);
}

/** The window of a range, in whole seconds; a relative range ends with the current second. */
export function resolveRange(r: Range, nowMs: number): Window {
  if (r.kind === 'absolute') return { after: r.after, before: r.before };
  const before = Math.floor(nowMs / 1000) + 1;
  return { after: before - r.seconds, before };
}

// ---------------------------------------------------------------------------
// Conditions: `op,key,value,...` with `!` escaping, so that commas and anything else survive.

const NULL_TOKEN = '!0';

function escapeToken(s: string): string {
  return s.replace(/!/g, '!!').replace(/,/g, '!,');
}

function splitTokens(s: string): (string | null)[] {
  const out: (string | null)[] = [];
  let cur = '';
  let isNull = false;
  for (let i = 0; i < s.length; i++) {
    const ch = s[i]!;
    if (ch === '!') {
      const nx = s[i + 1];
      if (nx === '!' || nx === ',') cur += nx;
      else if (nx === '0' && cur === '' && (s[i + 2] === ',' || i + 2 === s.length)) isNull = true;
      else throw new Error(`bad escape at ${i}`);
      i++;
    } else if (ch === ',') {
      out.push(isNull ? null : cur);
      cur = '';
      isNull = false;
    } else cur += ch;
  }
  out.push(isNull ? null : cur);
  return out;
}

export function encodeCondition(c: Condition): string {
  const values = 'values' in c ? c.values : [c.value];
  return [c.op, c.key, ...values].map((v) => (v === null ? NULL_TOKEN : escapeToken(v))).join(',');
}

export function decodeCondition(s: string): Condition {
  const [op, key, ...values] = splitTokens(s);
  if (typeof op !== 'string' || !(OPS as readonly string[]).includes(op)) throw new Error(`unknown operator in ${s}`);
  if (typeof key !== 'string' || key === '') throw new Error(`no key in ${s}`);
  if ((SET_OPS as readonly string[]).includes(op)) {
    if (values.length === 0) throw new Error(`no values in ${s}`);
    return { key, op: op as SetOp, values };
  }
  const [value, ...extra] = values;
  if (typeof value !== 'string' || extra.length > 0) throw new Error(`one value expected in ${s}`);
  return { key, op: op as ValueOp, value };
}

// ---------------------------------------------------------------------------
// Parameter kinds

const text = <O extends Owner>(owner: O, history: HistoryMode, dflt = '') =>
  param<string, O>({ owner, history, default: dflt, encode: (v) => (v === dflt ? [] : [v]), decode: (r) => r[0] ?? dflt });

const nullableText = <O extends Owner>(owner: O, history: HistoryMode) =>
  param<string | null, O>({ owner, history, default: null, encode: (v) => (v === null ? [] : [v]), decode: (r) => r[0] ?? null });

const choice = <T extends string, O extends Owner>(owner: O, history: HistoryMode, values: readonly T[], dflt: T) =>
  param<T, O>({
    owner,
    history,
    default: dflt,
    encode: (v) => (v === dflt ? [] : [v]),
    decode: (r) => {
      const v = r[0] ?? dflt;
      if (!(values as readonly string[]).includes(v)) throw new Error(`not one of ${values.join(', ')}: ${v}`);
      return v as T;
    },
  });

const flag = <O extends Owner>(owner: O, history: HistoryMode) =>
  param<boolean, O>({
    owner,
    history,
    default: false,
    encode: (v) => (v ? ['1'] : []),
    decode: (r) => r[0] === '1' || r[0] === 'true',
  });

const sameList = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((x, i) => x === b[i]);

/** A repeated parameter. An empty list differs from a non-empty default, so it is written as one empty entry. */
const list = <O extends Owner>(owner: O, history: HistoryMode, dflt: string[] = []) =>
  param<string[], O>({
    owner,
    history,
    default: dflt,
    encode: (v) => (sameList(v, dflt) ? [] : v.length === 0 ? [''] : v),
    decode: (r) => (r.length === 1 && r[0] === '' ? [] : r),
    equals: sameList,
  });

/** A list whose entries may be `null` ("no value"), in one parameter with the conditions' escaping. */
const nullableList = <O extends Owner>(owner: O, history: HistoryMode) =>
  param<(string | null)[], O>({
    owner,
    history,
    default: [],
    encode: (v) => (v.length === 0 ? [] : [v.map((x) => (x === null ? NULL_TOKEN : escapeToken(x))).join(',')]),
    decode: (r) => (r[0] === undefined ? [] : splitTokens(r[0])),
    equals: (a, b) => a.length === b.length && a.every((x, i) => x === b[i]),
  });

// ---------------------------------------------------------------------------
// The schema

export const PINNED_DEFAULT = [
  'level',
  'resource.attributes.service.name',
  'resource.attributes.host.name',
  'resource.attributes.k8s.namespace.name',
  'resource.attributes.k8s.pod.name',
  'resource.attributes.k8s.container.name',
];

export const PARAMS = {
  // frame: which view fills the main area, the logs or services at a glance (design 3.11)
  main: choice('frame', 'replace', ['logs', 'services'] as const, 'logs'),
  /** A view over the list that replaces it while open (the `listview` slot's `view` name), or `null`. */
  lv: nullableText('frame', 'replace'),
  // time
  range: param<Range, 'time'>({
    owner: 'time',
    history: 'push',
    default: { kind: 'relative', seconds: 3600 },
    encode: (v) => (v.kind === 'relative' && v.seconds === 3600 ? [] : [encodeRange(v)]),
    decode: (r) => decodeRange(r[0]!),
    equals: (a, b) => encodeRange(a) === encodeRange(b),
  }),
  zone: choice('time', 'replace', ['local', 'utc'] as const, 'local'),
  // live
  paused: flag('live', 'replace'),
  // query
  w: param<Condition[], 'query'>({
    owner: 'query',
    history: 'push',
    default: [],
    encode: (v) => v.map(encodeCondition),
    decode: (r) => r.map(decodeCondition),
    equals: (a, b) => sameList(a.map(encodeCondition), b.map(encodeCondition)),
  }),
  q: text('query', 'push'),
  qs: choice('query', 'push', ['body', 'all'] as const, 'body'),
  qm: choice('query', 'push', ['contains', 'equals'] as const, 'contains'),
  // chart
  by: text('chart', 'replace', 'level'),
  /** How many values of `by` get series of their own. */
  byn: choice('chart', 'replace', ['8', '16', '32'] as const, '8'),
  // fields
  pin: list('fields', 'replace', PINNED_DEFAULT),
  open: list('fields', 'replace'),
  // list
  view: choice('list', 'replace', ['lines', 'table'] as const, 'lines'),
  cols: list('list', 'replace'),
  order: choice('list', 'replace', ['newest', 'oldest'] as const, 'newest'),
  /** A row id, or `t:<nanoseconds>` for an instant. */
  anchor: nullableText('list', 'replace'),
  // record
  rec: nullableText('record', 'replace'),
  /** The "around this record" view; its format belongs to the record feature. */
  around: nullableText('record', 'replace'),
  // services at a glance
  /** The order of the services: by records, by name, by errors, or by the errors' share of the records. */
  ss: choice('services', 'replace', ['volume', 'name', 'errors', 'errorShare'] as const, 'volume'),
  sd: choice('services', 'replace', ['desc', 'asc'] as const, 'desc'),
  sq: text('services', 'replace'),
  /** Expanded rows by service name; `null` is the row of records with no service name. */
  sx: nullableList('services', 'replace'),
  // lab: the fake plugin's switches, development only
  fake: text('lab', 'replace', 'default'),
  seed: text('lab', 'replace', '1'),
  fakenow: text('lab', 'replace'),
  fail: text('lab', 'replace'),
  /** Shows the foundation's own slot contents even where a feature fills the slot (the check lists). */
  probe: flag('lab', 'replace'),
};

export type Params = typeof PARAMS;
export type ParamName = keyof Params;
export type ValueOf<K extends ParamName> = Params[K]['default'];
export type Address = { [K in ParamName]: ValueOf<K> };
export type ParamsOf<O extends Owner> = { [K in ParamName]: Params[K]['owner'] extends O ? K : never }[ParamName];
export type OwnParams<O extends Owner> = { [K in ParamsOf<O>]: ValueOf<K> };

export const PARAM_NAMES = Object.keys(PARAMS) as ParamName[];

/** The reserved name of the version parameter. */
const V = 'v';

export function defaults(): Address {
  const a = {} as Record<ParamName, unknown>;
  for (const k of PARAM_NAMES) a[k] = structuredClone(PARAMS[k].default);
  return a as Address;
}

export interface Decoded {
  address: Address;
  /** The version the address was written with; a missing one is read as the current version. */
  version: number;
  /** Parameters this version does not know: kept, so that writing the address does not lose them. */
  unknown: [string, string][];
  /** What could not be read; the page shows these and uses defaults instead. */
  problems: string[];
}

export function decodeAddress(search: string): Decoded {
  const sp = new URLSearchParams(search);
  const problems: string[] = [];
  let version = ADDRESS_VERSION;
  const v = sp.get(V);
  if (v !== null) {
    const n = Number(v);
    if (!Number.isInteger(n) || n < 1) problems.push(`unreadable version ${JSON.stringify(v)}; read as version ${ADDRESS_VERSION}`);
    else version = n;
  }
  if (version > ADDRESS_VERSION) problems.push(`the link was made by a newer page (version ${version}); read as version ${ADDRESS_VERSION}`);

  const address = defaults() as Record<ParamName, unknown>;
  const known = new Set<string>([V, ...PARAM_NAMES]);
  for (const k of PARAM_NAMES) {
    const raw = sp.getAll(k);
    if (raw.length === 0) continue;
    try {
      address[k] = (PARAMS[k] as ParamSpec<unknown>).decode(raw);
    } catch (e) {
      problems.push(`${k}: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
  const unknown: [string, string][] = [];
  for (const [k, val] of sp) if (!known.has(k)) unknown.push([k, val]);
  return { address: address as Address, version, unknown, problems };
}

/** The query string, with `?`; parameters at their defaults are left out. */
export function encodeAddress(a: Address, unknown: [string, string][] = []): string {
  const sp = new URLSearchParams();
  sp.set(V, String(ADDRESS_VERSION));
  for (const k of PARAM_NAMES) for (const s of (PARAMS[k] as ParamSpec<unknown>).encode(a[k])) sp.append(k, s);
  for (const [k, v] of unknown) sp.append(k, v);
  return `?${sp.toString()}`;
}

export function paramEquals<K extends ParamName>(k: K, a: ValueOf<K>, b: ValueOf<K>): boolean {
  const spec = PARAMS[k] as ParamSpec<ValueOf<K>>;
  return spec.equals ? spec.equals(a, b) : a === b;
}

/** Which parameters a change touches, and whether it adds a history step. */
export function changeOf(prev: Address, next: Address): { changed: ParamName[]; mode: HistoryMode | null } {
  const changed = PARAM_NAMES.filter((k) => !paramEquals(k, prev[k] as never, next[k] as never));
  if (changed.length === 0) return { changed, mode: null };
  return { changed, mode: changed.some((k) => PARAMS[k].history === 'push') ? 'push' : 'replace' };
}

/** The parameters that make the search: the conditions, the free text and its switches, the range, the order. */
const SEARCH_PARAMS = ['w', 'q', 'qs', 'qm', 'range', 'order'] as const satisfies readonly ParamName[];

/** Whether the user changed the search. A relative range resolved again (`refresh`) is not a write. */
export function changesSearch(prev: Address, next: Address): boolean {
  return SEARCH_PARAMS.some((k) => !paramEquals(k, prev[k] as never, next[k] as never));
}

/**
 * Q-D36: a change of the search ends the views over the list ("around" as "similar lines"); they show what
 * the earlier search led to. A write that opens a view (a saved search with its view) keeps it.
 */
export function endingListViews(prev: Address, next: Address): Address {
  if (next.lv === null || next.lv !== prev.lv || !changesSearch(prev, next)) return next;
  return { ...next, lv: null, around: null };
}

/**
 * "Copy link": the address with the range made absolute, so that the receiver asks the same window,
 * and the list anchored where it is.
 */
export function linkAddress(a: Address, nowMs: number, anchor?: string | null): Address {
  const w = resolveRange(a.range, nowMs);
  return { ...a, range: { kind: 'absolute', after: w.after, before: w.before }, anchor: anchor === undefined ? a.anchor : anchor };
}
