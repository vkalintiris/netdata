// The record panel's logic, free of React (design 3.6): the record's fields in groups, the body as a tree,
// the filter of the panel's search box, the facts in words, and the link to the record.

import type { ApiFailure } from '../../api/client';
import { linkAddress, type Address } from '../../state/address';
import { shortName } from '../../lib/fieldpath';
import { nanosToSeconds, parseNanos, type Pair, type Resource, type Row, type Scope, type TimeSource } from '../../api/wire';
import { levelOfNumber, levelOfText } from '../../lib/level';

// ---------------------------------------------------------------------------
// Fields and groups

/** One field of the record with all its values (a field with several values arrives as several pairs). */
export interface Entry {
  path: string;
  values: string[];
  /** Full lengths in bytes of the values the plugin cut; empty when nothing was cut. */
  cut: number[];
}

export type GroupId = 'body' | 'attributes' | 'scope' | 'resource' | 'other';

export interface Group {
  id: GroupId;
  title: string;
  entries: Entry[];
}

/** Pairs as entries, one per field in order of first appearance; `sort` orders them by short name. */
export function entriesOf(pairs: readonly Pair[], cut: ReadonlyMap<string, number[]>, sort: boolean): Entry[] {
  const byPath = new Map<string, Entry>();
  for (const [path, value] of pairs) {
    let e = byPath.get(path);
    if (!e) {
      e = { path, values: [], cut: cut.get(path) ?? [] };
      byPath.set(path, e);
    }
    e.values.push(value);
  }
  const out = [...byPath.values()];
  if (sort) out.sort((a, b) => compareNames(shortName(a.path), shortName(b.path)));
  return out;
}

function compareNames(a: string, b: string): number {
  const x = a.toLowerCase();
  const y = b.toLowerCase();
  return x < y ? -1 : x > y ? 1 : a < b ? -1 : a > b ? 1 : 0;
}

export function cutMap(row: Row): Map<string, number[]> {
  const m = new Map<string, number[]>();
  for (const [k, n] of row.cut ?? []) m.set(k, [...(m.get(k) ?? []), n]);
  return m;
}

/** The scope as fields with their stored paths. */
export function scopePairs(scope: Scope): Pair[] {
  const out: Pair[] = [];
  if (scope.name !== '') out.push(['scope.name', scope.name]);
  if (scope.version !== '') out.push(['scope.version', scope.version]);
  for (const [k, v] of scope.attributes) out.push([`scope.attributes.${k}`, v]);
  return out;
}

export function resourcePairs(resource: Resource): Pair[] {
  return resource.map(([k, v]) => [`resource.attributes.${k}`, v] as Pair);
}

/**
 * The record's fields by level. The body's pairs stay in stored order (they form the tree); attributes,
 * scope and resource are sorted by short name, so that a field is found among hundreds.
 */
export function groupsOf(row: Row, resource: Resource, scope: Scope): Group[] {
  const cut = cutMap(row);
  const body: Pair[] = [];
  const attributes: Pair[] = [];
  const other: Pair[] = [];
  for (const p of row.fields) {
    if (p[0].startsWith('body.')) body.push(p);
    else if (p[0].startsWith('attributes.')) attributes.push(p);
    else other.push(p);
  }
  const groups: Group[] = [
    { id: 'body', title: 'Body', entries: entriesOf(body, cut, false) },
    { id: 'attributes', title: 'Attributes', entries: entriesOf(attributes, cut, true) },
  ];
  // The wire puts only `attributes.*` and `body.*` in `fields`; anything else is still shown, not lost.
  if (other.length > 0) groups.push({ id: 'other', title: 'Other fields', entries: entriesOf(other, cut, true) });
  groups.push({ id: 'scope', title: 'Scope', entries: entriesOf(scopePairs(scope), cut, false) });
  groups.push({ id: 'resource', title: 'Resource', entries: entriesOf(resourcePairs(resource), cut, true) });
  return groups;
}

// ---------------------------------------------------------------------------
// The panel's search box: names (full and short) and values, case-insensitive

export function matchesText(term: string, ...texts: (string | null | undefined)[]): boolean {
  const t = term.trim().toLowerCase();
  if (t === '') return true;
  for (const s of texts) if (s != null && s.toLowerCase().includes(t)) return true;
  return false;
}

export function matchesEntry(e: Entry, term: string): boolean {
  return matchesText(term, e.path, shortName(e.path), ...e.values);
}

export function filterEntries(entries: readonly Entry[], term: string): Entry[] {
  return term.trim() === '' ? [...entries] : entries.filter((e) => matchesEntry(e, term));
}

// ---------------------------------------------------------------------------
// The body as a tree: `body.user.name` is `name` under `user` (a key `a.b` is the same field as a nested
// `a` with key `b`, design 2.1)

export interface BodyNode {
  name: string;
  /** The full path of the field (`body.user.name`). */
  path: string;
  /** The node's own values: empty for an inner node; several for a field with several values. */
  values: string[];
  cut: number[];
  children: BodyNode[];
}

export function bodyTree(pairs: readonly Pair[], cut: ReadonlyMap<string, number[]> = new Map()): BodyNode[] {
  const root: BodyNode = { name: '', path: 'body', values: [], cut: [], children: [] };
  const index = new Map<string, BodyNode>([['body', root]]);
  for (const [path, value] of pairs) {
    if (!path.startsWith('body.')) continue;
    let node = root;
    for (const part of path.slice('body.'.length).split('.')) {
      const p = `${node.path}.${part}`;
      let child = index.get(p);
      if (!child) {
        child = { name: part, path: p, values: [], cut: cut.get(p) ?? [], children: [] };
        index.set(p, child);
        node.children.push(child);
      }
      node = child;
    }
    node.values.push(value);
  }
  return root.children;
}

/** Nodes whose name, path or value matches, with their whole subtree; ancestors are kept to hold them. */
export function filterTree(nodes: readonly BodyNode[], term: string): BodyNode[] {
  if (term.trim() === '') return [...nodes];
  const out: BodyNode[] = [];
  for (const n of nodes) {
    if (matchesText(term, n.name, n.path, shortName(n.path), ...n.values)) out.push(n);
    else {
      const children = filterTree(n.children, term);
      if (children.length > 0) out.push({ ...n, values: [], children });
    }
  }
  return out;
}

export function countLeaves(nodes: readonly BodyNode[]): number {
  let n = 0;
  for (const x of nodes) n += (x.values.length > 0 ? 1 : 0) + countLeaves(x.children);
  return n;
}

// ---------------------------------------------------------------------------
// The record's own facts in words

/** Where the row's time comes from, in words (the plugin sends `record` or `observed`). */
export function timeSourceWords(source: TimeSource): string {
  return source === 'observed' ? 'observed time: the record has no time of its own' : 'record time';
}

/** What the derived level was taken from (design 2.5): the number when it is 1 to 24, else the text. */
export function levelSourceWords(row: Row): string {
  const n = row.severity_number === undefined ? undefined : Number(row.severity_number);
  if (n !== undefined && levelOfNumber(n) !== null) return `from the severity number ${row.severity_number}`;
  if (row.severity_text !== undefined && levelOfText(row.severity_text) !== null) return `from the severity text “${row.severity_text}”`;
  if (n === undefined && row.severity_text === undefined) return 'no severity was sent';
  return 'the severity sent is not one of the known levels';
}

/** W3C trace flags: the low byte; bit 0 is "sampled". */
export function flagsText(flags: number): string {
  const hex = `0x${(flags & 0xff).toString(16).padStart(2, '0')}`;
  return flags & 1 ? `${hex} sampled` : `${hex} not sampled`;
}

export function bytesText(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10 * 1024 ? 1 : 0)} KiB`;
  return `${(n / 1024 / 1024).toFixed(1)} MiB`;
}

// ---------------------------------------------------------------------------
// A link to this record

/** The range a link gives a record outside the page's window: an hour on each side of it. */
export const LINK_MARGIN = 3600;

/**
 * The address to share: the range made absolute and the list anchored at the record's time (so the list
 * opens around it, also when the record is gone; design 3.7). When the record is outside the page's window
 * (opened from a link or from the view around a record), the range becomes an hour on each side of it.
 */
export function recordLinkAddress(a: Address, resolvedAtMs: number, row: Row): Address {
  const linked = linkAddress({ ...a, rec: row.id }, resolvedAtMs, `t:${row.t}`);
  const s = nanosToSeconds(parseNanos(row.t));
  const r = linked.range;
  if (r.kind === 'absolute' && (s < r.after || s >= r.before))
    return { ...linked, range: { kind: 'absolute', after: s - LINK_MARGIN, before: s + LINK_MARGIN + 1 } };
  return linked;
}

/**
 * The words for a record that failed because its id is not one the agent can read (`invalid_id`): a link
 * cut short or edited. Asking again cannot help, so no Retry goes with them. `null` for any other failure.
 */
export function badIdWords(failure: ApiFailure): string | null {
  if (failure.kind !== 'rejected' || failure.error.code !== 'invalid_id') return null;
  return 'This link does not name a record: its record id is not one the agent can read. Check that the whole link was copied.';
}
