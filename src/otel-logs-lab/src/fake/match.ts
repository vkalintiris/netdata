// The operators of design 2.1, evaluated record by record. The real plugin answers them from bitmaps
// where it can; the fake reads every record, and states as `searched` what the real one would read.

import { isQueryKey } from '../lib/fieldpath';
import { LEVELS, levelRank } from '../lib/level';
import { OPS, SET_OPS, type Condition, type Query, type TextQuery } from '../api/wire';
import type { Dataset, FakeRecord } from './data';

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
  if (typeof q !== 'object' || q === null) throw new BadRequest('invalid', 'the query must be an object', at);
  const query = q as Query;
  if (!Number.isInteger(query.after) || !Number.isInteger(query.before))
    throw new BadRequest('invalid', 'after and before must be whole seconds', `${at}/after`);
  if (query.after >= query.before) throw new BadRequest('invalid', 'after must be before before', `${at}/after`);
  if (!Array.isArray(query.where)) throw new BadRequest('invalid', 'where must be a list', `${at}/where`);
  const where = query.where.map((c, i) => compileCondition(c, `${at}/where/${i}`));
  const families = new Set<string>();
  query.where.forEach((c, i) => {
    const f = `${c.key}\u0000${family(c.op)}`;
    if (families.has(f))
      throw new BadRequest('duplicate', `more than one condition of this kind on ${c.key}`, `${at}/where/${i}`);
    families.add(f);
  });
  let text: TextQuery | null = null;
  if (query.text !== undefined) {
    const t = query.text;
    if (typeof t.value !== 'string' || t.value === '') throw new BadRequest('invalid', 'the text is empty', `${at}/text/value`);
    if (t.match !== 'contains' && t.match !== 'equals') throw new BadRequest('invalid', 'match is contains or equals', `${at}/text/match`);
    if (t.scope !== 'body' && t.scope !== 'all') throw new BadRequest('invalid', 'scope is body or all', `${at}/text/scope`);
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

function compileCondition(c: Condition, at: string): Compiled {
  if (typeof c !== 'object' || c === null) throw new BadRequest('invalid', 'a condition must be an object', at);
  if (typeof c.key !== 'string' || !isQueryKey(c.key)) throw new BadRequest('unknown_key', `no such key: ${String(c.key)}`, `${at}/key`);
  if (!(OPS as readonly string[]).includes(c.op)) throw new BadRequest('unknown_op', `no such operator: ${String(c.op)}`, `${at}/op`);
  if ((c.key === 'trace_id' || c.key === 'span_id') && c.op !== 'in')
    throw new BadRequest('unsupported', `${c.key} accepts only "in"`, `${at}/op`);

  if ((SET_OPS as readonly string[]).includes(c.op)) {
    if (!('values' in c) || !Array.isArray(c.values) || c.values.length === 0)
      throw new BadRequest('invalid', 'values must be a non-empty list', `${at}/values`);
    c.values.forEach((v, i) => {
      if (v !== null && typeof v !== 'string') throw new BadRequest('invalid', 'a value is a string or null', `${at}/values/${i}`);
    });
    const listed = new Set(c.values.filter((v): v is string => v !== null));
    const missing = c.values.includes(null);
    const isIn = (values: string[] | undefined) =>
      values === undefined || values.length === 0 ? missing : values.some((v) => listed.has(v));
    return { cond: c, test: c.op === 'in' ? isIn : (values) => !isIn(values) };
  }

  if (!('value' in c) || typeof c.value !== 'string') throw new BadRequest('invalid', 'value must be a string', `${at}/value`);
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
        throw new BadRequest('invalid_regex', `the regular expression does not compile: ${(e as Error).message}`, `${at}/value`);
      }
      return { cond: c, test: (vs) => !!vs?.some((v) => re.test(v)) };
    }
    default: {
      const cmp = comparator(c.op);
      if (c.key === 'level') {
        const want = levelRank(value);
        if (want === null) throw new BadRequest('invalid', `not a level: ${value}; levels are ${LEVELS.join(', ')}`, `${at}/value`);
        return {
          cond: c,
          test: (vs) => !!vs?.some((v) => {
            const r = levelRank(v);
            return r !== null && cmp(r, want);
          }),
        };
      }
      const want = Number(value);
      if (value.trim() === '' || !Number.isFinite(want)) throw new BadRequest('invalid', `not a number: ${value}`, `${at}/value`);
      return {
        cond: c,
        test: (vs) => !!vs?.some((v) => {
          const n = Number(v);
          return v.trim() !== '' && Number.isFinite(n) && cmp(n, want);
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
