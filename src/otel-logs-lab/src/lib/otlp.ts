// A record as OTLP JSON (OTLP/JSON encoding): one LogRecord with its resource and scope. One copy for the
// record panel's OTLP view and for download. Values are as the wire gives them: strings, since a row does
// not carry the stored kinds.

import type { Pair, Resource, Row, Scope } from '../api/wire';

type AnyValue = { stringValue: string } | { arrayValue: { values: AnyValue[] } } | { kvlistValue: { values: KeyValue[] } };

interface KeyValue {
  key: string;
  value: AnyValue;
}

interface BodyNode {
  name: string;
  path: string;
  values: string[];
  children: BodyNode[];
}

/** `body.user.name` is `name` under `user`: a key `a.b` is the same field as a nested `a` with key `b`. */
function bodyTree(pairs: readonly Pair[]): BodyNode[] {
  const root: BodyNode = { name: '', path: 'body', values: [], children: [] };
  const index = new Map<string, BodyNode>([['body', root]]);
  for (const [path, value] of pairs) {
    let node = root;
    for (const part of path.slice('body.'.length).split('.')) {
      const p = `${node.path}.${part}`;
      let child = index.get(p);
      if (!child) {
        child = { name: part, path: p, values: [], children: [] };
        index.set(p, child);
        node.children.push(child);
      }
      node = child;
    }
    node.values.push(value);
  }
  return root.children;
}

function valueOf(values: readonly string[]): AnyValue {
  return values.length === 1 ? { stringValue: values[0]! } : { arrayValue: { values: values.map((v) => ({ stringValue: v })) } };
}

function attributesOf(pairs: readonly Pair[]): KeyValue[] {
  const byKey = new Map<string, string[]>();
  for (const [k, v] of pairs) {
    const list = byKey.get(k);
    if (list) list.push(v);
    else byKey.set(k, [v]);
  }
  const out: KeyValue[] = [];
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

/** The record as an OTLP `LogsData` object with one resource, one scope and one record. */
export function otlpOf(row: Row, resource: Resource, scope: Scope): unknown {
  const record: Record<string, unknown> = {};
  // `t` is the record's time only when its source says so; otherwise that time was not sent.
  if (row.t_source === 'record') record.timeUnixNano = row.t;
  const observed = row.t_source === 'observed' ? row.t : row.observed;
  if (observed !== undefined) record.observedTimeUnixNano = observed;
  // The wire sends it as stored text; OTLP JSON has a number.
  if (row.severity_number !== undefined) record.severityNumber = Number(row.severity_number);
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
    resourceLogs: [{ resource: { attributes: attributesOf(resource) }, scopeLogs: [{ scope: scopeOut, logRecords: [record] }] }],
  };
}
