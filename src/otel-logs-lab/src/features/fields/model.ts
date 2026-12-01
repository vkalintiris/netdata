// The fields panel's logic, apart from React (design 3.4): the paths a loaded row carries and their shares,
// the default pins, the grouping of the range's names by level, and the words the panel reads.

import type { Condition, Issue, Window } from '../../api/wire';
import type { LoadedRow, LoadedRows } from '../../state/rows';
import { PINNED_DEFAULT } from '../../state/address';
import { setConditionOf } from '../../state/query';
import type { FieldLevel } from '../../lib/fieldpath';

// ---------------------------------------------------------------------------
// The loaded rows

/** Every path a loaded row carries a value for, each once. */
export function rowPaths(lr: LoadedRow): Set<string> {
  const out = new Set<string>();
  const r = lr.row;
  if (r.level !== null) out.add('level');
  if (r.severity_text !== undefined) out.add('severity_text');
  if (r.severity_number !== undefined) out.add('severity_number');
  if (r.event_name !== undefined) out.add('event_name');
  if (r.trace_id !== undefined) out.add('trace_id');
  if (r.span_id !== undefined) out.add('span_id');
  if (r.body !== undefined) out.add('body');
  for (const [k] of r.fields) out.add(k);
  for (const [k] of lr.resource) out.add(`resource.attributes.${k}`);
  if (lr.scope.name !== '') out.add('scope.name');
  if (lr.scope.version !== '') out.add('scope.version');
  for (const [k] of lr.scope.attributes) out.add(`scope.attributes.${k}`);
  return out;
}

/** The values a loaded row has for a path (several for a field with several values). */
export function rowValues(lr: LoadedRow, path: string): string[] {
  const r = lr.row;
  switch (path) {
    case 'level':
      return r.level === null ? [] : [r.level];
    case 'severity_text':
      return r.severity_text === undefined ? [] : [r.severity_text];
    case 'severity_number':
      return r.severity_number === undefined ? [] : [String(r.severity_number)];
    case 'event_name':
      return r.event_name === undefined ? [] : [r.event_name];
    case 'trace_id':
      return r.trace_id === undefined ? [] : [r.trace_id];
    case 'span_id':
      return r.span_id === undefined ? [] : [r.span_id];
    case 'body':
      return r.body === undefined ? [] : [r.body];
    case 'scope.name':
      return lr.scope.name === '' ? [] : [lr.scope.name];
    case 'scope.version':
      return lr.scope.version === '' ? [] : [lr.scope.version];
  }
  const pick = (pairs: readonly (readonly [string, string])[], k: string) => pairs.filter(([x]) => x === k).map(([, v]) => v);
  if (path.startsWith('resource.attributes.')) return pick(lr.resource, path.slice('resource.attributes.'.length));
  if (path.startsWith('scope.attributes.')) return pick(lr.scope.attributes, path.slice('scope.attributes.'.length));
  return pick(r.fields, path);
}

export interface LoadedSummary {
  /** N, the loaded rows. */
  n: number;
  /** Paths with the number of loaded rows that carry them, most first, then by path. */
  fields: readonly (readonly [path: string, rows: number])[];
}

export function summarize(rows: readonly LoadedRow[]): LoadedSummary {
  const m = new Map<string, number>();
  for (const lr of rows) for (const p of rowPaths(lr)) m.set(p, (m.get(p) ?? 0) + 1);
  const fields = [...m.entries()].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  return { n: rows.length, fields };
}

// The store re-runs selectors on every publish and on every move of the record panel; the summary is
// computed once per list of rows.
const summaries = new WeakMap<readonly LoadedRow[], LoadedSummary>();

/** For `useLoadedRowsSelector`: stable, and cached per list of rows. */
export function selectSummary(s: LoadedRows): LoadedSummary {
  let v = summaries.get(s.rows);
  if (!v) summaries.set(s.rows, (v = summarize(s.rows)));
  return v;
}

export function sameSummary(a: LoadedSummary, b: LoadedSummary): boolean {
  if (a === b) return true;
  if (a.n !== b.n || a.fields.length !== b.fields.length) return false;
  return a.fields.every((f, i) => f[0] === b.fields[i]![0] && f[1] === b.fields[i]![1]);
}

export interface LoadedValues {
  n: number;
  /** Rows without a value for the path. */
  none: number;
  /** Values with the number of loaded rows that carry each, most first. */
  values: readonly (readonly [value: string, rows: number])[];
}

/** The distribution of one path among the loaded rows (a row with several values counts under each). */
export function loadedValues(rows: readonly LoadedRow[], path: string): LoadedValues {
  const m = new Map<string, number>();
  let none = 0;
  for (const lr of rows) {
    const vs = new Set(rowValues(lr, path));
    if (vs.size === 0) none++;
    for (const v of vs) m.set(v, (m.get(v) ?? 0) + 1);
  }
  const values = [...m.entries()].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  return { n: rows.length, none, values };
}

export function sameLoadedValues(a: LoadedValues, b: LoadedValues): boolean {
  if (a === b) return true;
  if (a.n !== b.n || a.none !== b.none || a.values.length !== b.values.length) return false;
  return a.values.every((v, i) => v[0] === b.values[i]![0] && v[1] === b.values[i]![1]);
}

// ---------------------------------------------------------------------------
// Pins

/** Always shown among the default pins; the others only when the range has them. */
const ALWAYS = new Set(['level', 'resource.attributes.service.name']);

export function isDefaultPins(pin: readonly string[]): boolean {
  return pin.length === PINNED_DEFAULT.length && pin.every((p, i) => p === PINNED_DEFAULT[i]);
}

export interface Pins {
  /** Shown in the pinned section. */
  shown: string[];
  /** The user's pins that the range does not have; named on one line. */
  absent: string[];
  /** The user pinned nothing: the defaults stand. */
  isDefault: boolean;
}

/**
 * The pinned section. With the defaults, a default the range does not have is left out silently; a field
 * the user pinned and the range does not have is named as absent.
 */
export function pinsOf(pin: readonly string[], present: (path: string) => boolean): Pins {
  const isDefault = isDefaultPins(pin);
  const shown: string[] = [];
  const absent: string[] = [];
  for (const p of pin) {
    if (ALWAYS.has(p) || present(p)) shown.push(p);
    else if (!isDefault) absent.push(p);
  }
  return { shown, absent, isDefault };
}

/**
 * The pin list after pinning or unpinning `path` from the panel. Pinning while the defaults stand keeps
 * only the defaults that are shown, so that absent defaults do not turn into the user's own pins.
 */
export function togglePin(pin: readonly string[], shownDefaults: readonly string[], path: string): string[] {
  if (pin.includes(path)) return pin.filter((p) => p !== path);
  const base = isDefaultPins(pin) ? shownDefaults : pin;
  return [...base, path];
}

// ---------------------------------------------------------------------------
// All fields in the files of the range

export const LEVEL_ORDER: readonly FieldLevel[] = ['resource', 'scope', 'attribute', 'body', 'record'];

export const GROUP_TITLE: Record<FieldLevel, string> = {
  resource: 'Resource',
  scope: 'Scope',
  attribute: 'Attributes',
  body: 'Body',
  record: 'Record',
};

export interface NamedField {
  key: string;
  short: string;
  level: FieldLevel;
  services: number;
}

export type ListItem =
  | { kind: 'group'; level: FieldLevel; count: number; collapsed: boolean }
  | { kind: 'field'; field: NamedField };

/**
 * Groups names by level, in `LEVEL_ORDER`, keeping the given order inside each group (by services when the
 * names come as the plugin sorts them, by rank when they come from a search). A collapsed group keeps its
 * heading.
 */
export function groupNames(names: readonly NamedField[], collapsed: ReadonlySet<FieldLevel> = new Set()): ListItem[] {
  const by = new Map<FieldLevel, NamedField[]>();
  for (const n of names) {
    let g = by.get(n.level);
    if (!g) by.set(n.level, (g = []));
    g.push(n);
  }
  const out: ListItem[] = [];
  for (const level of LEVEL_ORDER) {
    const g = by.get(level);
    if (!g) continue;
    const c = collapsed.has(level);
    out.push({ kind: 'group', level, count: g.length, collapsed: c });
    if (!c) for (const field of g) out.push({ kind: 'field', field });
  }
  return out;
}

/** The services that the query's conditions choose files by, in words; `null` when there is none. */
export function serviceScope(where: readonly Condition[]): string | null {
  const parts: string[] = [];
  for (const key of ['resource.attributes.service.name', 'resource.attributes.service.namespace']) {
    const c = setConditionOf(where as Condition[], key);
    if (!c) continue;
    const what = key.endsWith('namespace') ? 'namespace' : 'service';
    const vals = c.values.map((v) => (v === null ? 'no value' : v)).join(', ');
    parts.push(c.op === 'in' ? `${what} ${vals}` : `${what} not ${vals}`);
  }
  return parts.length > 0 ? parts.join('; ') : null;
}

// ---------------------------------------------------------------------------
// Words

const nf = new Intl.NumberFormat('en-US');
export const num = (n: number) => nf.format(n);

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${num(n)} ${n === 1 ? one : many}`;
}

/** "in 14 of 120 services" */
export function servicesWords(n: number, total: number): string {
  return total > 0 ? `in ${num(n)} of ${plural(total, 'service')}` : `in ${plural(n, 'service')}`;
}

/** A share as a whole percent, never 0 % or 100 % unless it is exactly that. */
export function percent(part: number, whole: number): string {
  if (whole <= 0) return '–';
  if (part === 0) return '0%';
  if (part === whole) return '100%';
  const p = Math.round((part / whole) * 100);
  return `${Math.min(99, Math.max(1, p))}%`;
}

const UNITS = [
  { s: 86_400, one: 'day' },
  { s: 3600, one: 'hour' },
  { s: 60, one: 'minute' },
  { s: 1, one: 'second' },
] as const;

/**
 * "counted the newest 12 of 90 days": the covered part of the window, in the unit of the window. When the
 * covered part is less than one of that unit, it is said in the largest unit it fills.
 */
export function coverageWords(window: Window, covered: Window | null, verb = 'counted'): string {
  const total = Math.max(0, window.before - window.after);
  const done = covered ? Math.max(0, Math.min(covered.before, window.before) - Math.max(covered.after, window.after)) : 0;
  const unit = UNITS.find((u) => total >= 2 * u.s) ?? UNITS[3];
  const whole = Math.round(total / unit.s);
  const part = Math.floor(done / unit.s);
  if (done > 0 && part === 0) {
    const small = UNITS.find((u) => done >= u.s) ?? UNITS[3];
    return `${verb} the newest ${plural(Math.floor(done / small.s), small.one)} of ${plural(whole, unit.one)}`;
  }
  return `${verb} the newest ${num(part)} of ${plural(whole, unit.one)}`;
}

/** "about 40 s left", "about 3 min left". */
export function leftWords(ms: number): string {
  if (ms < 1000) return 'less than a second left';
  const s = Math.round(ms / 1000);
  if (s < 90) return `about ${s} s left`;
  const m = Math.round(s / 60);
  if (m < 90) return `about ${m} min left`;
  return `about ${Math.round(m / 60)} h left`;
}

/** An issue of a request, in words; `null` for an issue about another section's key. */
export function issueWords(issue: Issue, key: string | null): string | null {
  switch (issue.kind) {
    case 'source_failed':
      return `${plural(issue.files, 'file')} could not be read${issue.detail ? ` (${issue.detail})` : ''}`;
    case 'uncounted':
      if (key !== null && issue.key !== key) return null;
      return `${plural(issue.records, 'record')} in ${plural(issue.files, 'file')} could not be counted by value: the field has too many values there`;
    case 'remote_unavailable':
      return `${plural(issue.files, 'file')} ${issue.files === 1 ? 'is' : 'are'} only in remote storage and ${issue.files === 1 ? 'was' : 'were'} not read${issue.detail ? ` (${issue.detail})` : ''}`;
    case 'budget':
      return `the walk stopped at its time budget${issue.detail ? ` (${issue.detail})` : ''}`;
  }
}

/**
 * What else stops and continues with this section: the other sections of the shared `stats` request
 * (`SectionView.sharedWith`), in words; `null` when it serves this section alone.
 */
export function sharedWords(sharedWith: readonly string[], key: string): string | null {
  let chart = false;
  let fields = 0;
  for (const s of sharedWith) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(s);
    } catch {
      continue;
    }
    if (!Array.isArray(parsed)) continue;
    if (parsed[0] === 't') chart = true;
    else if (parsed[0] === 'v' && parsed[1] !== key) fields++;
  }
  const parts: string[] = [];
  if (chart) parts.push('the chart');
  if (fields > 0) parts.push(`the counts of ${plural(fields, 'other field')}`);
  return parts.length > 0 ? `also stops ${parts.join(' and ')}` : null;
}

/** How a value is selected by the query's set condition on the key. */
export type Selection = 'included' | 'excluded';

export function selectionOf(where: readonly Condition[], key: string): Map<string | null, Selection> {
  const out = new Map<string | null, Selection>();
  const c = setConditionOf(where as Condition[], key);
  if (c) for (const v of c.values) out.set(v, c.op === 'in' ? 'included' : 'excluded');
  return out;
}

/** The query has a condition of any family on this key (counts then leave it out, design 2.4). */
export function hasConditionOn(where: readonly Condition[], key: string): boolean {
  return where.some((c) => c.key === key);
}

/** Values whose text contains `term`, case-insensitively; "no value" matches its words. */
export function filterValues<T extends readonly [string | null, number]>(values: readonly T[], term: string): T[] {
  const t = term.trim().toLowerCase();
  if (t === '') return values.slice();
  return values.filter(([v]) => (v === null ? 'no value' : v).toLowerCase().includes(t));
}
