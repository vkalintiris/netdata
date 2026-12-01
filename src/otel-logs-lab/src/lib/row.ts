// What a row is made of, in words (design 3.5): its service, its text message or else its pairs (the body's
// leaves in stored order, then the attributes), the values at a path, and the text a copied row becomes.
// One copy for the list, similar lines and download.

import { parseNanos, type Pair, type Row } from '../api/wire';
import type { LoadedRow } from '../state/rows';
import { shortName } from './fieldpath';
import { lookOf } from './level';
import { formatNanos, zoneLabel, type Zone } from './time';

export const SERVICE_KEY = 'resource.attributes.service.name';

/** The row's service name, or `null` ("no service name"). */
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

/** The keys of `pairsOf`, each once, in the same order. */
export function pairKeys(row: Row): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const [k] of pairsOf(row)) {
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(k);
  }
  return out;
}

/** The message, or for a record without one its pairs as `name=value` separated by spaces. */
export function messageText(row: Row): string {
  return messageOf(row) ?? pairsOf(row).map(([k, v]) => `${shortName(k)}=${v}`).join(' ');
}

/**
 * The values a record has for a path, as sent; empty when it has none. An empty scope name or version is
 * none (the wire sends `''` for a scope without them); any other empty string is a value.
 */
export function valuesAt(lr: LoadedRow, path: string): string[] {
  const { row, resource, scope } = lr;
  const one = (v: string | number | undefined | null) => (v === undefined || v === null ? [] : [String(v)]);
  switch (path) {
    case 'level':
      return one(row.level);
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
    return resource.filter((p) => p[0] === k).map((p) => p[1]);
  }
  if (path.startsWith('scope.attributes.')) {
    const k = path.slice('scope.attributes.'.length);
    return scope.attributes.filter((p) => p[0] === k).map((p) => p[1]);
  }
  return row.fields.filter((p) => p[0] === path).map((p) => p[1]);
}

/** As `valuesAt`, with `[null]` when there is none ("no value" is a value like the others, for menus). */
export function valuesOrNone(lr: LoadedRow, path: string): (string | null)[] {
  const v = valuesAt(lr, path);
  return v.length > 0 ? v : [null];
}

export type CopyShape = { view: 'lines' } | { view: 'table'; cols: readonly string[] };

/** A row as text: the whole message or every pair, never what a line had room for. */
export function rowText(lr: LoadedRow, zone: Zone, shape: CopyShape): string {
  const ns = parseNanos(lr.row.t);
  const time = `${formatNanos(ns, zone, { precision: 'ns' })} ${zoneLabel(zone, Number(ns / 1_000_000n))}`;
  if (shape.view === 'table') {
    const cells = shape.cols.map((c) => valuesAt(lr, c).join(', '));
    return [time, ...cells].join('\t');
  }
  return `${time} ${lookOf(lr.row.level).name} ${serviceOf(lr) ?? '(no service)'} ${messageText(lr.row)}`;
}
