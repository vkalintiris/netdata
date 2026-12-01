// The query model (design 2.1, 3.2): conditions and free text, the rule of at most one condition per key
// and operator family, the words a chip reads, and the operators that fit a field.

import { useCallback, useMemo } from 'react';
import { fieldLevel, shortName, type FieldLevel } from '../lib/fieldpath';
import type { Condition, Op, Query, TextQuery, ValueCondition, ValueKind, Window } from '../api/wire';
import { addressStore, useAddressState } from './store';
import type { Address } from './address';

export type Family = 'set' | 'contains' | 'regex' | 'lower' | 'upper';

/**
 * Five families, as the plugin's filter has them: `in`/`not_in`; `contains`; `regex`; the lower bounds; the
 * upper bounds. A range is two conditions.
 */
export function family(op: Op): Family {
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
    case 'lt':
    case 'lte':
      return 'upper';
  }
}

export function sameSlot(a: Condition, b: Condition): boolean {
  return a.key === b.key && family(a.op) === family(b.op);
}

/** Adds or replaces the condition with the same key and family, in place. */
export function setCondition(where: Condition[], c: Condition): Condition[] {
  const i = where.findIndex((x) => sameSlot(x, c));
  if (i < 0) return [...where, c];
  const out = where.slice();
  out[i] = c;
  return out;
}

export function removeCondition(where: Condition[], c: Condition): Condition[] {
  return where.filter((x) => !sameSlot(x, c));
}

/** The set condition (`in` or `not_in`) on a key, if any. */
export function setConditionOf(where: Condition[], key: string): Extract<Condition, { values: unknown }> | undefined {
  return where.find((x): x is Extract<Condition, { values: unknown }> => x.key === key && family(x.op) === 'set');
}

const without = (values: (string | null)[], v: string | null) => values.filter((x) => x !== v);

/**
 * Include a value: added to an `in`; taken out of a `not_in` (which goes when empty); otherwise the
 * condition becomes `in [value]`.
 */
export function include(where: Condition[], key: string, value: string | null): Condition[] {
  const c = setConditionOf(where, key);
  if (c?.op === 'in') return c.values.includes(value) ? where : setCondition(where, { ...c, values: [...c.values, value] });
  if (c?.op === 'not_in' && c.values.includes(value)) {
    const rest = without(c.values, value);
    return rest.length > 0 ? setCondition(where, { ...c, values: rest }) : removeCondition(where, c);
  }
  return setCondition(where, { key, op: 'in', values: [value] });
}

/**
 * Exclude a value: added to a `not_in`; taken out of an `in` (an `in` left empty becomes
 * `not_in [value]`, not "no filter"); otherwise the condition becomes `not_in [value]`.
 */
export function exclude(where: Condition[], key: string, value: string | null): Condition[] {
  const c = setConditionOf(where, key);
  if (c?.op === 'not_in') return c.values.includes(value) ? where : setCondition(where, { ...c, values: [...c.values, value] });
  if (c?.op === 'in' && c.values.includes(value)) {
    const rest = without(c.values, value);
    return setCondition(where, rest.length > 0 ? { ...c, values: rest } : { key, op: 'not_in', values: [value] });
  }
  return setCondition(where, { key, op: 'not_in', values: [value] });
}

/** Only this value: the set condition on the key becomes `in [value]`. */
export function onlyThis(where: Condition[], key: string, value: string | null): Condition[] {
  return setCondition(where, { key, op: 'in', values: [value] });
}

/**
 * "This level and above": `level gte <level>`. A set condition that only includes levels is dropped, since it
 * would narrow the new one; an exclusion stays.
 */
export function atLeastLevel(where: Condition[], level: string): Condition[] {
  const set = setConditionOf(where, 'level');
  const rest = set?.op === 'in' ? removeCondition(where, set) : where;
  return setCondition(rest, { key: 'level', op: 'gte', value: level });
}

/** The operators that fit a field, from the kinds of its values (`fields`) and its key. */
export function operatorsFor(key: string, kinds: readonly ValueKind[]): Op[] {
  if (key === 'trace_id' || key === 'span_id') return ['in'];
  if (key === 'level') return ['in', 'not_in', 'gte', 'gt', 'lte', 'lt'];
  const ops = new Set<Op>(['in', 'not_in']);
  if (kinds.length === 0 || kinds.includes('str') || kinds.includes('bytes')) {
    ops.add('contains');
    ops.add('regex');
  }
  if (kinds.includes('int') || kinds.includes('double')) for (const op of ['gt', 'gte', 'lt', 'lte'] as const) ops.add(op);
  return [...ops];
}

export interface ConditionWords {
  name: string;
  level: FieldLevel;
  /** The operator in words, as design 3.2 says. */
  verb: string;
  /** The values; `null` is "no value". Empty when the verb says it all ("is set", "is missing"). */
  values: (string | null)[];
  /** "(or is missing)" for a negation. */
  suffix: string | null;
}

const VERBS: Record<Exclude<Op, 'in' | 'not_in'>, string> = {
  contains: 'contains',
  regex: 'matches',
  gt: 'is greater than',
  gte: 'is at least',
  lt: 'is less than',
  lte: 'is at most',
};

export function describeCondition(c: Condition): ConditionWords {
  const base = { name: shortName(c.key), level: fieldLevel(c.key) };
  if (c.op === 'in') {
    if (c.values.length === 1 && c.values[0] === null) return { ...base, verb: 'is missing', values: [], suffix: null };
    return { ...base, verb: c.values.length > 1 ? 'is one of' : 'is', values: c.values, suffix: null };
  }
  if (c.op === 'not_in') {
    const listed = c.values.filter((v) => v !== null);
    const notMissing = c.values.includes(null);
    if (listed.length === 0) return { ...base, verb: 'is set', values: [], suffix: null };
    // `not_in` also matches records without the field, unless `null` is listed too.
    return {
      ...base,
      verb: listed.length > 1 ? 'is none of' : 'is not',
      values: listed,
      suffix: notMissing ? '(and is set)' : '(or is missing)',
    };
  }
  const v = c as ValueCondition;
  return { ...base, verb: VERBS[v.op], values: [v.value], suffix: null };
}

/** The wire query of the address for a window. */
export function queryOf(a: Address, w: Window): Query {
  const q: Query = { after: w.after, before: w.before, where: a.w };
  if (a.q !== '') q.text = { value: a.q, match: a.qm, scope: a.qs };
  return q;
}

/** The current question's query; the same object until the address or window changes. */
export function useQuery(): Query {
  const { address, window } = useAddressState();
  return useMemo(() => queryOf(address, window), [address, window]);
}

/** Conditions and text, with edits that keep the one-per-family rule. Writes through the address. */
export function useQueryModel() {
  const { address } = useAddressState();
  const where = address.w;
  const set = useCallback((w: Condition[]) => addressStore().set('query', { w }), []);
  return {
    where,
    text: address.q === '' ? null : ({ value: address.q, match: address.qm, scope: address.qs } satisfies TextQuery),
    setWhere: set,
    setCondition: (c: Condition) => set(setCondition(where, c)),
    removeCondition: (c: Condition) => set(removeCondition(where, c)),
    include: (key: string, value: string | null) => set(include(where, key, value)),
    exclude: (key: string, value: string | null) => set(exclude(where, key, value)),
    onlyThis: (key: string, value: string | null) => set(onlyThis(where, key, value)),
    atLeastLevel: (level: string) => set(atLeastLevel(where, level)),
    setText: (t: Partial<TextQuery>) =>
      addressStore().set('query', {
        ...(t.value !== undefined ? { q: t.value } : {}),
        ...(t.match ? { qm: t.match } : {}),
        ...(t.scope ? { qs: t.scope } : {}),
      }),
  };
}
