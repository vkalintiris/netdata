// The record panel's logic, free of React (design 3.6): the record's fields in groups, the body as a tree,
// the filter of the panel's search box, the source of "around this record", the OTLP JSON view, and the
// addresses the panel writes (a link to the record, the logs of its trace).

import { linkAddress, type Address } from '../../state/address';
import { shortName } from '../../lib/fieldpath';
import { nanosToSeconds, parseNanos, type Condition, type Pair, type Resource, type Row, type RowsRequest, type Scope, type TimeSource, type Window } from '../../api/wire';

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

export const TIME_SOURCE_WORDS: Record<TimeSource, string> = {
  record: 'record time',
  observed: 'observed time: the record has no time of its own',
  ingest: 'time of ingestion: the record has no record or observed time',
};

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

/** One line of text for a record: its text body, else its body's leaves and then its attributes. */
export function lineText(row: Row, max = 300): string {
  if (row.body !== undefined) return row.body.length > max ? row.body.slice(0, max) : row.body;
  const parts: string[] = [];
  let len = 0;
  const pairs = [...row.fields.filter(([k]) => k.startsWith('body.')), ...row.fields.filter(([k]) => !k.startsWith('body.'))];
  for (const [k, v] of pairs) {
    const s = `${shortName(k)}=${v}`;
    parts.push(s);
    len += s.length + 1;
    if (len >= max) break;
  }
  return parts.join(' ').slice(0, max);
}

// ---------------------------------------------------------------------------
// Around this record: the source of the lines before and after (design 3.6)

/** The resource keys that name a source, in the order the design fixes. */
export const SOURCE_KEYS = ['k8s.pod.name', 'container.id', 'service.instance.id', 'host.name'] as const;
export type SourceKey = (typeof SOURCE_KEYS)[number] | 'service';

const SOURCE_WORDS: Record<SourceKey, string> = {
  'k8s.pod.name': 'same pod',
  'container.id': 'same container',
  'service.instance.id': 'same instance',
  'host.name': 'same host',
  service: 'same service',
};

export interface Source {
  key: SourceKey;
  /** The source's own value; for `service`, the service name (`null`: records without one). */
  value: string | null;
  service: string | null;
  /** "same pod: checkout-7f9". */
  label: string;
  where: Condition[];
}

function first(resource: Resource, key: string): string | null {
  for (const [k, v] of resource) if (k === key) return v;
  return null;
}

/**
 * Every source the record has, in the fixed order, each together with the service, and last the service
 * alone. The first is the default; the others narrow or widen it.
 */
export function sourcesOf(resource: Resource): Source[] {
  const service = first(resource, 'service.name');
  // "No service name" is a stream of its own, so it is matched as the field being absent.
  const serviceCond: Condition = { key: 'resource.attributes.service.name', op: 'in', values: [service] };
  const out: Source[] = [];
  for (const key of SOURCE_KEYS) {
    const value = first(resource, key);
    if (value === null) continue;
    out.push({
      key,
      value,
      service,
      label: `${SOURCE_WORDS[key]}: ${value}`,
      where: [serviceCond, { key: `resource.attributes.${key}`, op: 'in', values: [value] }],
    });
  }
  out.push({ key: 'service', value: service, service, label: `${SOURCE_WORDS.service}: ${service ?? 'no service name'}`, where: [serviceCond] });
  return out;
}

/** The source the address names, or the default when it names none this record has. */
export function pickSource(sources: readonly Source[], wanted: string | null): Source {
  return sources.find((s) => s.key === wanted) ?? sources[0]!;
}

export const DAY = 86_400;

/**
 * The two questions of the around view: older lines (backward from the record) and newer lines (forward),
 * each in its own window of `days` days on its side of the record, whatever the page's range.
 */
export function aroundRequests(
  row: Row,
  where: Condition[],
  days: { older: number; newer: number },
  limit: number,
): { older: RowsRequest; newer: RowsRequest } {
  const s = nanosToSeconds(parseNanos(row.t));
  return {
    older: { op: 'rows', query: { after: s - DAY * days.older, before: s + 1, where }, limit, direction: 'backward', anchor: { id: row.id } },
    newer: { op: 'rows', query: { after: s, before: s + DAY * days.newer + 1, where }, limit, direction: 'forward', anchor: { id: row.id } },
  };
}

// ---------------------------------------------------------------------------
// The logs of the record's trace: a condition on the trace id, an hour on each side of the record

export const TRACE_MARGIN = 3600;

export function traceLogs(row: Row): { where: Condition[]; window: Window } | null {
  if (!row.trace_id) return null;
  const s = nanosToSeconds(parseNanos(row.t));
  return { where: [{ key: 'trace_id', op: 'in', values: [row.trace_id] }], window: { after: s - TRACE_MARGIN, before: s + TRACE_MARGIN + 1 } };
}

// ---------------------------------------------------------------------------
// A link to this record

/**
 * The address to share: the range made absolute and the list anchored at the record. When the record is
 * outside the page's window (opened from a link or from the around view), the range becomes an hour on
 * each side of it, so that the receiver's list holds it.
 */
export function recordLinkAddress(a: Address, resolvedAtMs: number, row: Row): Address {
  const linked = linkAddress({ ...a, rec: row.id }, resolvedAtMs, row.id);
  const s = nanosToSeconds(parseNanos(row.t));
  const r = linked.range;
  if (r.kind === 'absolute' && (s < r.after || s >= r.before))
    return { ...linked, range: { kind: 'absolute', after: s - TRACE_MARGIN, before: s + TRACE_MARGIN + 1 } };
  return linked;
}

// ---------------------------------------------------------------------------
// The record as OTLP JSON: one LogRecord with its resource and scope, in the OTLP/JSON encoding. Values are
// as the wire gives them: strings (the stored kinds are not on a row).

type AnyValue = { stringValue: string } | { arrayValue: { values: AnyValue[] } } | { kvlistValue: { values: KeyValue[] } };
interface KeyValue {
  key: string;
  value: AnyValue;
}

function valueOf(values: readonly string[]): AnyValue {
  return values.length === 1 ? { stringValue: values[0]! } : { arrayValue: { values: values.map((v) => ({ stringValue: v })) } };
}

function attributesOf(pairs: readonly Pair[]): KeyValue[] {
  const out: KeyValue[] = [];
  const byKey = new Map<string, string[]>();
  for (const [k, v] of pairs) {
    const list = byKey.get(k);
    if (list) list.push(v);
    else byKey.set(k, [v]);
  }
  for (const [key, values] of byKey) out.push({ key, value: valueOf(values) });
  return out;
}

/** A node with values and children cannot be one OTLP value: its children follow it under dotted keys. */
function kvlistOf(nodes: readonly BodyNode[], prefix = ''): KeyValue[] {
  const out: KeyValue[] = [];
  for (const n of nodes) {
    const key = prefix + n.name;
    if (n.values.length > 0) {
      out.push({ key, value: valueOf(n.values) });
      if (n.children.length > 0) out.push(...kvlistOf(n.children, `${key}.`));
    } else out.push({ key, value: { kvlistValue: { values: kvlistOf(n.children) } } });
  }
  return out;
}

export function otlpOf(row: Row, resource: Resource, scope: Scope): unknown {
  const record: Record<string, unknown> = {};
  // `t` is the record's time only when its source says so; otherwise that time was not sent.
  if (row.t_source === 'record') record.timeUnixNano = row.t;
  const observed = row.t_source === 'observed' ? row.t : row.observed;
  if (observed !== undefined) record.observedTimeUnixNano = observed;
  if (row.severity_number !== undefined) record.severityNumber = row.severity_number;
  if (row.severity_text !== undefined) record.severityText = row.severity_text;
  if (row.event_name !== undefined) record.eventName = row.event_name;
  const bodyPairs = row.fields.filter(([k]) => k.startsWith('body.'));
  if (row.body !== undefined) record.body = { stringValue: row.body };
  else if (bodyPairs.length > 0) record.body = { kvlistValue: { values: kvlistOf(bodyTree(bodyPairs)) } };
  const attrs = attributesOf(row.fields.filter(([k]) => k.startsWith('attributes.')).map(([k, v]) => [k.slice('attributes.'.length), v] as Pair));
  if (attrs.length > 0) record.attributes = attrs;
  if (row.flags !== undefined) record.flags = row.flags;
  if (row.trace_id !== undefined) record.traceId = row.trace_id;
  if (row.span_id !== undefined) record.spanId = row.span_id;

  const scopeOut: Record<string, unknown> = {};
  if (scope.name !== '') scopeOut.name = scope.name;
  if (scope.version !== '') scopeOut.version = scope.version;
  if (scope.attributes.length > 0) scopeOut.attributes = attributesOf(scope.attributes);

  return {
    resourceLogs: [
      {
        resource: { attributes: attributesOf(resource) },
        scopeLogs: [{ scope: scopeOut, logRecords: [record] }],
      },
    ],
  };
}
