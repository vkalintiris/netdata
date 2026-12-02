// The query model (design 2.1, 3.2): conditions and free text, the rule of at most one condition per key
// and operator family, the words a chip reads, and the operators that fit a field.

import { useCallback, useMemo } from 'react';
import { fieldLevel, shortName, type FieldLevel } from '../lib/fieldpath';
import type { Condition, Op, Query, SetCondition, TextQuery, ValueCondition, ValueKind, Window } from '../api/wire';
import { levelRank } from '../lib/level';
import { addressStore, useAddressState } from './store';
import { encodeCondition, type Address } from './address';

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

/**
 * What placing a condition did: `placed` with the new list, or `clash` when another condition of the same key
 * and family is there already. Nothing is replaced silently: the caller decides (the query bar opens
 * `existing` for editing with `edited`, the existing condition under the new operator, its values kept).
 */
export type Placement =
  | { kind: 'placed'; where: Condition[] }
  | { kind: 'clash'; existing: Condition; index: number; family: Family; edited: Condition };

/** The condition `c` under another operator of its family, its values kept (`in` and `not_in`, `gt` and `gte`, …). */
export function withOperator(c: Condition, op: Op): Condition {
  if (family(op) !== family(c.op)) throw new Error(`${op} is not of the family of ${c.op}`);
  return { ...c, op } as Condition;
}

/**
 * Puts `next` into the list: in place of the condition it edits (`editing`), else at the end. When another
 * condition holds its key and family, nothing changes and the clash is reported; the same condition again
 * is placed as a no-op.
 */
export function placeCondition(where: readonly Condition[], next: Condition, editing: Condition | null = null): Placement {
  const index = where.findIndex((c) => sameSlot(c, next) && !(editing && sameSlot(c, editing)));
  if (index >= 0) {
    const existing = where[index]!;
    if (encodeCondition(existing) === encodeCondition(next)) return { kind: 'placed', where: where.slice() };
    return { kind: 'clash', existing, index, family: family(next.op), edited: withOperator(existing, next.op) };
  }
  return { kind: 'placed', where: replaceCondition(where, next, editing) };
}

/**
 * Puts `next` into the list and drops any other condition of its key and family: in place of the one it
 * edits, else in place of the one in its slot, else at the end. For callers that mean to replace (the value
 * menu's "only this", "logs of this service").
 */
export function replaceCondition(where: readonly Condition[], next: Condition, editing: Condition | null = null): Condition[] {
  const at = editing ? where.findIndex((c) => sameSlot(c, editing)) : -1;
  const base = editing ? where.filter((c) => !sameSlot(c, editing)) : where.slice();
  const clash = base.findIndex((c) => sameSlot(c, next));
  if (clash >= 0) {
    base[clash] = next;
    return base;
  }
  if (at < 0) return [...base, next];
  base.splice(Math.min(at, base.length), 0, next);
  return base;
}

/**
 * Adds or replaces the condition with the same key and family, in place. Kept under this name only for
 * `features/similar/actions.ts`, until it uses `closeListViewAddingCondition`: new code calls
 * `replaceCondition` or `placeCondition`.
 */
export function setCondition(where: Condition[], c: Condition): Condition[] {
  return replaceCondition(where, c);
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
  if (c?.op === 'in') return c.values.includes(value) ? where : replaceCondition(where, { ...c, values: [...c.values, value] });
  if (c?.op === 'not_in' && c.values.includes(value)) {
    const rest = without(c.values, value);
    return rest.length > 0 ? replaceCondition(where, { ...c, values: rest }) : removeCondition(where, c);
  }
  return replaceCondition(where, { key, op: 'in', values: [value] });
}

/**
 * Exclude a value: added to a `not_in`; taken out of an `in` (an `in` left empty becomes
 * `not_in [value]`, not "no filter"); otherwise the condition becomes `not_in [value]`.
 */
export function exclude(where: Condition[], key: string, value: string | null): Condition[] {
  const c = setConditionOf(where, key);
  if (c?.op === 'not_in') return c.values.includes(value) ? where : replaceCondition(where, { ...c, values: [...c.values, value] });
  if (c?.op === 'in' && c.values.includes(value)) {
    const rest = without(c.values, value);
    return replaceCondition(where, rest.length > 0 ? { ...c, values: rest } : { key, op: 'not_in', values: [value] });
  }
  return replaceCondition(where, { key, op: 'not_in', values: [value] });
}

/** Only this value: the set condition on the key becomes `in [value]`. */
export function onlyThis(where: Condition[], key: string, value: string | null): Condition[] {
  return replaceCondition(where, { key, op: 'in', values: [value] });
}

/**
 * "This level and above": `level gte <level>`. A set condition that only includes levels is dropped, since it
 * would narrow the new one; an exclusion stays.
 */
export function atLeastLevel(where: Condition[], level: string): Condition[] {
  const set = setConditionOf(where, 'level');
  const rest = set?.op === 'in' ? removeCondition(where, set) : where;
  return replaceCondition(rest, { key: 'level', op: 'gte', value: level });
}

/**
 * Conditions added to others for one question (a section's extra conditions, a condition added by a named
 * action), combined by family, because the plugin refuses two conditions of one family on one key:
 * - `where`: the combined list, the base's order kept, conditions on new slots at the end;
 * - `nothing`: no record can match (an empty intersection of values), so the count is zero;
 * - `clash`: two conditions that cannot be combined (`contains` with `contains`, `regex` with `regex`, a bound
 *   that is not a number or a level); `message` says which.
 */
export type Combination =
  | { kind: 'where'; where: Condition[] }
  | { kind: 'nothing'; key: string }
  | { kind: 'clash'; key: string; family: Family; message: string };

/**
 * Combines `extra` into `base` slot by slot: `in` with `in` keeps the values in both; `not_in` with `not_in`
 * excludes the values of either; `in` with `not_in` keeps the included values not excluded (an `in`); two
 * lower or two upper bounds keep the stricter (`level` in the order of the levels). `contains` and `regex`
 * cannot be combined with their own kind.
 */
export function combineConditions(base: readonly Condition[], extra: readonly Condition[]): Combination {
  const where = base.slice();
  for (const c of extra) {
    const i = where.findIndex((x) => sameSlot(x, c));
    if (i < 0) {
      where.push(c);
      continue;
    }
    const merged = mergeSlot(where[i]!, c);
    if (merged.kind !== 'condition') return merged;
    where[i] = merged.condition;
  }
  return { kind: 'where', where };
}

type Merged = { kind: 'condition'; condition: Condition } | Exclude<Combination, { kind: 'where' }>;

function mergeSlot(a: Condition, b: Condition): Merged {
  const f = family(a.op);
  if ('values' in a && 'values' in b) {
    let values: (string | null)[];
    let op: SetCondition['op'] = 'in';
    if (a.op === 'in' && b.op === 'in') values = a.values.filter((v) => b.values.includes(v));
    else if (a.op === 'not_in' && b.op === 'not_in') {
      op = 'not_in';
      values = [...a.values];
      for (const v of b.values) if (!values.includes(v)) values.push(v);
    } else {
      const [inc, exc] = a.op === 'in' ? [a.values, b.values] : [b.values, a.values];
      values = inc.filter((v) => !exc.includes(v));
    }
    if (values.length === 0) return { kind: 'nothing', key: a.key };
    return { kind: 'condition', condition: { key: a.key, op, values } };
  }
  if (f === 'contains' || f === 'regex')
    return { kind: 'clash', key: a.key, family: f, message: `two \`${a.op}\` conditions on \`${a.key}\` cannot be combined into one` };
  const va = boundValue(a as ValueCondition);
  const vb = boundValue(b as ValueCondition);
  if (va === null || vb === null)
    return { kind: 'clash', key: a.key, family: f, message: `the bounds on \`${a.key}\` cannot be compared: ${a.key === 'level' ? 'not a level' : 'not a number'}` };
  const strictOp = f === 'lower' ? 'gt' : 'lt';
  // The stricter bound: the larger lower bound, the smaller upper one; at the same value, the strict operator.
  const aWins = va === vb ? a.op === strictOp : f === 'lower' ? va > vb : va < vb;
  return { kind: 'condition', condition: aWins ? a : b };
}

/** A bound as a number to compare: a level by its rank, any other key by its number; `null` when neither. */
function boundValue(c: ValueCondition): number | null {
  if (c.key === 'level') return levelRank(c.value);
  const n = Number(c.value);
  return c.value.trim() !== '' && Number.isFinite(n) ? n : null;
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
    /** Writes when placed; a clash writes nothing and is returned for the caller to settle. */
    placeCondition: (c: Condition, editing: Condition | null = null): Placement => {
      const p = placeCondition(where, c, editing);
      if (p.kind === 'placed') set(p.where);
      return p;
    },
    replaceCondition: (c: Condition, editing: Condition | null = null) => set(replaceCondition(where, c, editing)),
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
