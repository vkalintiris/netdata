// The operators of design 2.1, evaluated record by record. The real plugin answers them from bitmaps
// where it can; the fake reads every record, and states as `searched` what the real one would read.

import { isQueryKey } from '../lib/fieldpath';
import { levelRank } from '../lib/level';
import { CONDITIONS_MAX, OPS, SET_OPS, type Condition, type Query, type TextQuery } from '../api/wire';
import type { Dataset, FakeRecord } from './data';
import { numberOf } from '../lib/number';

export class BadRequest extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly at: string,
  ) {
    super(message);
  }
}

/** Every value of every field of a record, as text. Built once per record. */
const maps = new WeakMap<FakeRecord, Map<string, string[]>>();

export function fieldMap(ds: Dataset, r: FakeRecord): Map<string, string[]> {
  let m = maps.get(r);
  if (m) return m;
  m = new Map();
  const add = (k: string, v: string) => {
    const xs = m!.get(k);
    if (xs) xs.push(v);
    else m!.set(k, [v]);
  };
  for (const [k, v] of ds.resources[r.resource]!) add(`resource.attributes.${k}`, String(v));
  const scope = ds.scopes[r.scope]!;
  add('scope.name', scope.name);
  if (scope.version) add('scope.version', scope.version);
  for (const [k, v] of scope.attributes) add(`scope.attributes.${k}`, String(v));
  if (r.severity_text !== undefined) add('severity_text', r.severity_text);
  if (r.severity_number !== undefined) add('severity_number', String(r.severity_number));
  if (r.level !== null) add('level', r.level);
  if (r.event_name !== undefined) add('event_name', r.event_name);
  if (r.trace_id !== undefined) add('trace_id', r.trace_id);
  if (r.span_id !== undefined) add('span_id', r.span_id);
  if (r.body !== undefined) add('body', r.body);
  for (const [k, v] of r.fields) add(k, String(v));
  maps.set(r, m);
  return m;
}

/** A condition made ready to test: regexes compiled, numbers parsed. */
export interface Compiled {
  cond: Condition;
  test(values: string[] | undefined): boolean;
}

/** Checks a query as the plugin would, answering 400 with `at` for the first mistake. */
export function compileQuery(q: unknown, at = '/query'): { query: Query; where: Compiled[]; text: TextQuery | null } {
  if (typeof q !== 'object' || q === null) throw new BadRequest('invalid_request', 'the query must be an object', at);
  const query = q as Query;
  if (!Number.isInteger(query.after) || !Number.isInteger(query.before))
    throw new BadRequest('invalid_window', 'after and before must be whole seconds', `${at}/after`);
  if (query.after >= query.before) throw new BadRequest('invalid_window', 'after must be before before', `${at}/after`);
  if (!Array.isArray(query.where)) throw new BadRequest('invalid_request', 'where must be a list', `${at}/where`);
  if (query.where.length > CONDITIONS_MAX) throw new BadRequest('out_of_range', `\`where\` takes at most ${CONDITIONS_MAX} conditions`, `${at}/where`);
  // As the plugin's filter: condition by condition, the key, then a second condition of its family on that
  // key, then the values; the first mistake is the answer.
  const seen = new Set<string>();
  const where: Compiled[] = [];
  query.where.forEach((c, i) => {
    const here = `${at}/where/${i}`;
    checkShape(c, here);
    const slot = `${c.key}\u0000${family(c.op)}`;
    if (seen.has(slot)) throw new BadRequest('repeated_condition', `\`${c.key}\` has a second \`${c.op}\` condition of the same kind`, here);
    seen.add(slot);
    where.push(compileCondition(c, here));
  });
  let text: TextQuery | null = null;
  if (query.text !== undefined) {
    const t = query.text;
    if (typeof t.value !== 'string' || t.value === '') throw new BadRequest('empty_term', 'the text is empty', `${at}/text`);
    if (t.match !== 'contains' && t.match !== 'equals') throw new BadRequest('invalid_request', 'match is contains or equals', `${at}/text/match`);
    if (t.scope !== 'body' && t.scope !== 'all') throw new BadRequest('invalid_request', 'scope is body or all', `${at}/text/scope`);
    text = t;
  }
  return { query, where, text };
}

/** At most one condition per key and family (2.1); five families, as the plugin's filter has them. */
export function family(op: string): string {
  switch (op) {
    case 'in':
    case 'not_in':
      return 'set';
    case 'contains':
      return 'contains';
    case 'regex':
      return 'regex';
    case 'gt':
    case 'gte':
      return 'lower';
    default:
      return 'upper';
  }
}

/** What the plugin checks before the family: an object, a key it can filter, a known operator. */
function checkShape(c: Condition, at: string): void {
  if (typeof c !== 'object' || c === null) throw new BadRequest('invalid_request', 'a condition must be an object', at);
  if (typeof c.key !== 'string' || !isQueryKey(c.key)) throw new BadRequest('unknown_key', `\`${String(c.key)}\` is not a key that can be filtered`, at);
  if (!(OPS as readonly string[]).includes(c.op)) throw new BadRequest('unknown_operator', `no such operator: ${String(c.op)}`, `${at}/op`);
}

function compileCondition(c: Condition, at: string): Compiled {
  if ((c.key === 'trace_id' || c.key === 'span_id') && c.op !== 'in')
    throw new BadRequest('operator_not_allowed', `\`${c.key}\` takes only \`in\`, not \`${c.op}\``, at);
  if (c.key === 'level' && (c.op === 'contains' || c.op === 'regex'))
    throw new BadRequest('operator_not_allowed', `\`level\` does not take \`${c.op}\``, at);

  if ((SET_OPS as readonly string[]).includes(c.op)) {
    if (!('values' in c) || !Array.isArray(c.values)) throw new BadRequest('invalid_request', 'values must be a list', `${at}/values`);
    c.values.forEach((v, i) => {
      if (v !== null && typeof v !== 'string') throw new BadRequest('invalid_request', 'a value is a string or null', `${at}/values/${i}`);
    });
    if (c.values.length === 0) throw new BadRequest('no_values', `the condition on \`${c.key}\` lists no values`, at);
    const listed = new Set(c.values.filter((v): v is string => v !== null));
    const missing = c.values.includes(null);
    const isIn = (values: string[] | undefined) =>
      values === undefined || values.length === 0 ? missing : values.some((v) => listed.has(v));
    return { cond: c, test: c.op === 'in' ? isIn : (values) => !isIn(values) };
  }

  if (!('value' in c) || typeof c.value !== 'string') throw new BadRequest('invalid_request', 'value must be a string', `${at}/value`);
  const value = c.value;
  switch (c.op) {
    case 'contains': {
      const needle = value.toLowerCase();
      return { cond: c, test: (vs) => !!vs?.some((v) => v.toLowerCase().includes(needle)) };
    }
    case 'regex': {
      let re: RegExp;
      try {
        re = new RegExp(`^(?:${value})$`, 'u');
      } catch (e) {
        throw new BadRequest('invalid_regex', `the regular expression on \`${c.key}\` does not compile: ${(e as Error).message}`, at);
      }
      return { cond: c, test: (vs) => !!vs?.some((v) => re.test(v)) };
    }
    default: {
      const cmp = comparator(c.op);
      if (c.key === 'level') {
        const want = levelRank(value);
        if (want === null) throw new BadRequest('unknown_level', `\`${value}\` is not a level`, at);
        return {
          cond: c,
          test: (vs) => !!vs?.some((v) => {
            const r = levelRank(v);
            return r !== null && cmp(r, want);
          }),
        };
      }
      const want = numberOf(value);
      if (want === null) throw new BadRequest('invalid_number', `\`${value}\` in the condition on \`${c.key}\` is not a number`, at);
      return {
        cond: c,
        test: (vs) => !!vs?.some((v) => {
          const n = numberOf(v);
          return n !== null && cmp(n, want);
        }),
      };
    }
  }
}

function comparator(op: string): (a: number, b: number) => boolean {
  switch (op) {
    case 'gt':
      return (a, b) => a > b;
    case 'gte':
      return (a, b) => a >= b;
    case 'lt':
      return (a, b) => a < b;
    default:
      return (a, b) => a <= b;
  }
}

export function textMatches(text: TextQuery, fields: Map<string, string[]>): boolean {
  const needle = text.value.toLowerCase();
  for (const [k, vs] of fields) {
    if (text.scope === 'body' && k !== 'body' && !k.startsWith('body.')) continue;
    for (const v of vs) if (text.match === 'equals' ? v === text.value : v.toLowerCase().includes(needle)) return true;
  }
  return false;
}

/** Whether a record matches every condition except those on `skipKey` (for a key's own values). */
export function matches(ds: Dataset, r: FakeRecord, where: Compiled[], text: TextQuery | null, skipKey?: string): boolean {
  const m = fieldMap(ds, r);
  for (const c of where) {
    if (c.cond.key === skipKey) continue;
    if (!c.test(m.get(c.cond.key))) return false;
  }
  return text === null || textMatches(text, m);
}
