// What a row shows and copies (design 3.5): the message, or for a record without a text message its pairs
// (the body's leaves in stored order, then attributes); the values of a column's path; the free text
// highlighted; the text a copied row becomes.

import { parseNanos, type Pair, type Row, type TextQuery } from '../../api/wire';
import { lookOf } from '../../lib/level';
import { shortName } from '../../lib/fieldpath';
import { formatNanos, zoneLabel, type Zone } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';

export const SERVICE_KEY = 'resource.attributes.service.name';

export function serviceOf(lr: LoadedRow): string | null {
  for (const [k, v] of lr.resource) if (k === 'service.name') return v;
  return null;
}

/** The record's text message: a text body that is not empty. */
export function messageOf(row: Row): string | null {
  return row.body !== undefined && row.body !== '' ? row.body : null;
}

/** The pairs of a record without a text message: the body's leaves in stored order, then the attributes. */
export function pairsOf(row: Row): Pair[] {
  const body: Pair[] = [];
  const attrs: Pair[] = [];
  for (const p of row.fields) {
    if (p[0].startsWith('body.')) body.push(p);
    else if (p[0].startsWith('attributes.')) attrs.push(p);
  }
  return body.concat(attrs);
}

/** The width of a pair as shown: `name=value` and a space. */
function pairChars(p: Pair): number {
  return shortName(p[0]).length + p[1].length + 2;
}

/**
 * As many pairs as fit `budget` characters; at least one, so that a long first value still shows (the line
 * cuts it). `more` counts the pairs left out.
 */
export function pairsWithin(pairs: readonly Pair[], budget: number): { shown: Pair[]; more: number } {
  const shown: Pair[] = [];
  let used = 0;
  for (const p of pairs) {
    const w = pairChars(p);
    if (shown.length > 0 && used + w > budget) break;
    shown.push(p);
    used += w;
  }
  return { shown, more: pairs.length - shown.length };
}

/** A value cut to what a row can show; the record holds the rest. */
export function clip(text: string, budget: number): string {
  return text.length > budget ? text.slice(0, budget) : text;
}

/** The values a record has for a path; `[null]` when it has none ("no value" is a value like others). */
export function valuesAt(lr: LoadedRow, path: string): (string | null)[] {
  const { row, resource, scope } = lr;
  const one = (v: string | number | undefined | null) => [v === undefined || v === null ? null : String(v)];
  let out: string[];
  switch (path) {
    case 'level':
      return [row.level];
    case 'severity_text':
      return one(row.severity_text);
    case 'severity_number':
      return one(row.severity_number);
    case 'event_name':
      return one(row.event_name);
    case 'trace_id':
      return one(row.trace_id);
    case 'span_id':
      return one(row.span_id);
    case 'body':
      return one(row.body);
    case 'scope.name':
      return one(scope.name === '' ? null : scope.name);
    case 'scope.version':
      return one(scope.version === '' ? null : scope.version);
  }
  if (path.startsWith('resource.attributes.')) {
    const k = path.slice('resource.attributes.'.length);
    out = resource.filter((p) => p[0] === k).map((p) => p[1]);
  } else if (path.startsWith('scope.attributes.')) {
    const k = path.slice('scope.attributes.'.length);
    out = scope.attributes.filter((p) => p[0] === k).map((p) => p[1]);
  } else {
    out = row.fields.filter((p) => p[0] === path).map((p) => p[1]);
  }
  return out.length > 0 ? out : [null];
}

// ---------------------------------------------------------------------------
// The free text, highlighted where it is searched

export interface Highlight {
  /** Lower case for `contains`; as typed for `equals`. */
  term: string;
  match: TextQuery['match'];
  scope: TextQuery['scope'];
}

export function highlightOf(text: TextQuery | undefined): Highlight | null {
  if (!text || text.value === '') return null;
  return { term: text.match === 'contains' ? text.value.toLowerCase() : text.value, match: text.match, scope: text.scope };
}

/** Whether the free text searches the values of this path (2.1: `body` scope is the body and its leaves). */
export function searches(h: Highlight, path: string): boolean {
  return h.scope === 'all' || path === 'body' || path.startsWith('body.');
}

export interface Segment {
  text: string;
  mark: boolean;
}

/** Splits a value into marked and unmarked parts. */
export function segments(value: string, h: Highlight | null): Segment[] {
  if (!h) return [{ text: value, mark: false }];
  if (h.match === 'equals') return [{ text: value, mark: value === h.term }];
  const lower = value.toLowerCase();
  const out: Segment[] = [];
  let from = 0;
  // Lower-casing keeps the length for the scripts logs use; a mismatch only shifts a mark, never loses text.
  for (let at = lower.indexOf(h.term); at >= 0 && h.term !== ''; at = lower.indexOf(h.term, at + h.term.length)) {
    if (at > from) out.push({ text: value.slice(from, at), mark: false });
    out.push({ text: value.slice(at, at + h.term.length), mark: true });
    from = at + h.term.length;
  }
  if (from < value.length || out.length === 0) out.push({ text: value.slice(from), mark: false });
  return out;
}

// ---------------------------------------------------------------------------
// Copying

export type CopyShape = { view: 'lines' } | { view: 'table'; cols: readonly string[] };

/** A row as text: the whole message or every pair, never what the line had room for. */
export function rowText(lr: LoadedRow, zone: Zone, shape: CopyShape): string {
  const ns = parseNanos(lr.row.t);
  const time = `${formatNanos(ns, zone, { precision: 'ns' })} ${zoneLabel(zone, Number(ns / 1_000_000n))}`;
  if (shape.view === 'table') {
    const cells = shape.cols.map((c) => valuesAt(lr, c).map((v) => (v === null ? '' : v)).join(', '));
    return [time, ...cells].join('\t');
  }
  const message = messageOf(lr.row) ?? pairsOf(lr.row).map(([k, v]) => `${shortName(k)}=${v}`).join(' ');
  return `${time} ${lookOf(lr.row.level).name} ${serviceOf(lr) ?? '(no service)'} ${message}`;
}
