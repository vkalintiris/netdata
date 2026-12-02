// The fields panel's logic, apart from React (design 3.4): the shares of the loaded rows, where an opened
// field shows its values, the grouping of the range's names by level, and the words the panel reads.
// Pins, coverage and issue words, and plurals are shared (`state/pins.ts`, `lib/coverage.ts`).

import type { Condition, Issue, Level } from '../../api/wire';
import { num, plural } from '../../lib/coverage';
import type { FieldLevel } from '../../lib/fieldpath';
import { lookOf } from '../../lib/level';
import { rowPaths } from '../../state/pins';
import { setConditionOf } from '../../state/query';
import type { LoadedRow, LoadedRows } from '../../state/rows';

// ---------------------------------------------------------------------------
// The loaded rows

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
// Where an opened field shows its values

/** The sections of the panel; `opened` is the short list under the pins for fields no list shows. */
export type Place = 'pinned' | 'loaded' | 'all' | 'opened';

/**
 * An opened field shows its values in one place: under its pin; else in the list it was opened from, while
 * that list holds it; else the first list that holds it; else under the pins as "opened" (a field opened by
 * a link, not in any list on screen).
 */
export function placeOf(
  path: string,
  where: { pinned: ReadonlySet<string>; loaded: ReadonlySet<string>; all: ReadonlySet<string> | null; clicked: Place | undefined },
): Place {
  if (where.pinned.has(path)) return 'pinned';
  const holds = (p: Place) => (p === 'loaded' ? where.loaded.has(path) : p === 'all' ? where.all?.has(path) === true : false);
  if (where.clicked && holds(where.clicked)) return where.clicked;
  if (holds('loaded')) return 'loaded';
  if (holds('all')) return 'all';
  return 'opened';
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

export const SERVICE_NAME = 'resource.attributes.service.name';

/** "in 14 of 120 services" */
export function servicesWords(n: number, total: number): string {
  if (total === 1 && n === 1) return 'in the only service';
  return total > 0 ? `in ${num(n)} of ${plural(total, 'service')}` : `in ${plural(n, 'service')}`;
}

/**
 * How many services carry a name, short and long. For the service name itself, "35 of 36" means that one
 * service sends records without a name (its files form a service of their own), so it says that.
 */
export function servicesInfo(key: string, n: number, total: number): { short: string; long: string } {
  if (key === SERVICE_NAME) {
    const unnamed = Math.max(0, total - n);
    if (unnamed === 0) return { short: 'all', long: total === 1 ? 'the only service sends a name' : `every one of the ${plural(total, 'service')} sends a name` };
    return {
      short: `${num(unnamed)} unnamed`,
      long: `${unnamed === 1 ? 'one service sends' : `${num(unnamed)} services send`} records without a service name`,
    };
  }
  return { short: `${num(n)}/${num(total)}`, long: servicesWords(n, total) };
}

/** One line on the fields whose meaning is not in their name. */
export const FIELD_NOTES: Readonly<Record<string, string>> = {
  level: 'derived: from the severity number, else the severity text',
  severity_text: 'as sent; level is derived from it when there is no number',
  severity_number: 'as sent (1 to 24); level is derived from it first',
};

/**
 * A counted value as the panel shows it. `level` uses the chart's names ("no severity", "unknown
 * severity"), so the field and the chart's legend read the same.
 */
export function valueLabel(key: string, value: string | null): string {
  if (key === 'level' && (value === null || value === 'unknown')) return lookOf(value as Level).name;
  if (value === null) return 'no value';
  return value === '' ? '(empty)' : value;
}

/** A share as a whole percent, never 0 % or 100 % unless it is exactly that. */
export function percent(part: number, whole: number): string {
  if (whole <= 0) return '–';
  if (part === 0) return '0%';
  if (part === whole) return '100%';
  const p = Math.round((part / whole) * 100);
  return `${Math.min(99, Math.max(1, p))}%`;
}

/**
 * The share of records that carry an opened field. Its own total (`matches`) is said as "matching records"
 * only when it is the page's total; otherwise the sentence says why the two differ. Records whose values
 * could not be counted (`unknown`) are in `matches` but not in `carrying`: for them it is not known.
 */
export function presenceWords(o: {
  /** Records known to carry the field: `matches − null − uncounted`. */
  carrying: number;
  matches: number;
  /** Records whose values could not be counted (`uncounted`). */
  unknown: number;
  /** The query has a condition on this field: its counts leave it out. */
  ownFilter: boolean;
  /** The field's count covers the whole range. */
  done: boolean;
  /** The page's total when it is complete, else `null`. */
  pageTotal: number | null;
  /** Held in live mode: the page's total has moved on. */
  held: boolean;
  /** When held, the window of the counts ("from 14:02:10 to 14:08:10"), which a refresh moves. */
  heldIn?: string;
}): string {
  let noun = 'matching records';
  let why = '';
  if (o.held && o.heldIn !== undefined) noun = o.ownFilter ? `records that matched the other conditions ${o.heldIn}` : `records that matched ${o.heldIn}`;
  else if (o.ownFilter) noun = 'records that match the other conditions';
  else if (!o.done) noun = 'records counted so far';
  else if (!o.held && o.pageTotal !== null && o.pageTotal !== o.matches) {
    noun = 'records';
    why = `; counted ${o.matches > o.pageTotal ? 'later' : 'earlier'} than the chart, which shows ${num(o.pageTotal)}`;
  }
  // Only uncounted records may carry it: what is true and useful comes first, "at least 0 of" would say
  // nothing. The counted records have no value, and `unknown` is every matching record of the files that
  // could not count it, with or without the field (seen on `qd`): an upper bound.
  if (o.carrying === 0 && o.unknown > 0)
    return `Too many different values to count. Search its values below, or see those of the loaded rows. At most ${num(o.unknown)} of the ${num(o.matches)} ${noun} have it${why}.`;
  const share = `${o.unknown > 0 ? 'at least ' : ''}${num(o.carrying)} of ${num(o.matches)}`;
  const rest = o.unknown > 0 ? `; for ${num(o.unknown)} of them it is not known.` : '.';
  return `In ${share} ${noun} (${percent(o.carrying, o.matches)})${why}${rest}`;
}

/**
 * Why an opened field's counts are incomplete: records whose values could not be counted (`uncounted > 0`).
 * `null` when every record was counted.
 */
export function uncountedWords(uncounted: number, matches: number, distinctAtLeast: number): string | null {
  if (uncounted <= 0) return null;
  const many = distinctAtLeast > 0 ? ` (at least ${plural(distinctAtLeast, 'distinct value')})` : '';
  return `Incomplete: ${num(uncounted)} of ${plural(matches, 'record')} could not be counted by value: the field has too many values in some files${many}.`;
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

/** What the issues of a value search leave out, in one line; `null` when nothing. */
export function missingWords(issues: readonly Issue[]): string | null {
  let remote = 0;
  let failed = 0;
  for (const i of issues) {
    if (i.kind === 'remote_unavailable') remote += i.files;
    else if (i.kind === 'source_failed') failed += i.files;
  }
  const parts: string[] = [];
  if (remote > 0) parts.push(`${plural(remote, 'file')} in remote storage ${remote === 1 ? 'was' : 'were'} not searched`);
  if (failed > 0) parts.push(`${plural(failed, 'file')} could not be read`);
  return parts.length > 0 ? `Some values may be missing: ${parts.join('; ')}.` : null;
}
