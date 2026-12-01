// The condition builder's logic (design 3.2), apart from React so that it can be tested whole: a draft goes
// from a field name to an operator to values, and is placed into the conditions keeping one condition per
// key and family.

import { LEVELS, type Condition, type FieldInfo, type Op, type ValueKind } from '../../api/wire';
import { fieldLevel, isQueryKey, type FieldLevel } from '../../lib/fieldpath';
import { family, operatorsFor, removeCondition, sameSlot } from '../../state/query';

export type Draft =
  | { stage: 'field'; text: string }
  | { stage: 'op'; key: string; text: string }
  | { stage: 'value'; key: string; op: Op; values: (string | null)[]; text: string };

export const EMPTY_DRAFT: Draft = { stage: 'field', text: '' };

export const isSetOp = (op: Op): op is 'in' | 'not_in' => op === 'in' || op === 'not_in';

/** Operators in words, as the builder offers them; a chip says them as `describeCondition` does. */
export const OP_WORDS: Record<Op, string> = {
  in: 'is one of',
  not_in: 'is not (or is missing)',
  contains: 'contains',
  regex: 'matches the regular expression',
  gt: 'is greater than',
  gte: 'is at least',
  lt: 'is less than',
  lte: 'is at most',
};

// ---------------------------------------------------------------------------
// Options

export type Option =
  | { kind: 'heading'; label: string }
  | { kind: 'field'; path: string; info: FieldInfo | null }
  | { kind: 'op'; op: Op }
  | { kind: 'value'; value: string | null; selected: boolean; typed: boolean; count?: number };

export const isPickable = (o: Option) => o.kind !== 'heading';

const LEVEL_ORDER: FieldLevel[] = ['resource', 'scope', 'attribute', 'body', 'record'];
const LEVEL_HEADINGS: Record<FieldLevel, string> = {
  resource: 'Resource attributes',
  scope: 'Scope',
  attribute: 'Record attributes',
  body: 'Body',
  record: 'Record fields',
};

export const FIELD_OPTIONS_LIMIT = 100;

/** The names of the range as the shared `state/fieldnames.ts` gives them. */
export interface Names {
  names: readonly FieldInfo[];
  search(term: string, limit?: number): FieldInfo[];
}

/** Field names for the typed text, grouped by level; a typed full path not in the list can be used as it is. */
export function fieldOptions(names: Names, text: string): Option[] {
  const found = names.search(text, FIELD_OPTIONS_LIMIT);
  const out: Option[] = [];
  const typed = text.trim();
  if (isQueryKey(typed) && !names.names.some((f) => f.key === typed)) out.push({ kind: 'field', path: typed, info: null });
  for (const level of LEVEL_ORDER) {
    const group = found.filter((f) => fieldLevel(f.key) === level);
    if (group.length === 0) continue;
    out.push({ kind: 'heading', label: LEVEL_HEADINGS[level] });
    for (const f of group) out.push({ kind: 'field', path: f.key, info: f });
  }
  return out;
}

/** The kinds of a key's values: from `fields`, else what the key itself says. */
export function kindsOf(key: string, fields: readonly FieldInfo[]): ValueKind[] {
  const f = fields.find((x) => x.key === key);
  if (f) return f.kinds;
  return key === 'severity_number' ? ['int'] : [];
}

export function opOptions(key: string, kinds: readonly ValueKind[], text: string): Option[] {
  const t = text.trim().toLowerCase();
  return operatorsFor(key, kinds)
    .filter((op) => t === '' || OP_WORDS[op].includes(t) || op.includes(t))
    .map((op) => ({ kind: 'op', op }));
}

/** Keys whose values are completed from a fixed list or not at all, so that no `suggest` is asked. */
export function suggestsFor(key: string, op: Op): boolean {
  if (key === 'level' || key === 'trace_id' || key === 'span_id') return false;
  return isSetOp(op) || op === 'contains';
}

const LEVEL_NAMES: string[] = [...LEVELS, 'unknown'];

/** The values of a field that is open in the fields panel, with their exact counts (`useCountedValues`). */
export interface Counted {
  values: readonly [string | null, number][];
  null: number;
}

/**
 * Values to offer: the typed text first when it is not offered otherwise; then the counted values when the
 * field is open, else the suggestions (or the levels); then "no value" for the list operators.
 */
export function valueOptions(d: Extract<Draft, { stage: 'value' }>, suggestions: readonly string[], counted: Counted | null = null): Option[] {
  const typed = d.text;
  const t = typed.toLowerCase();
  const counts = new Map<string | null, number>();
  let pool: string[];
  if (d.key === 'level') {
    // `unknown` and "no value" only in the lists (2.1, R2).
    pool = (isSetOp(d.op) ? LEVEL_NAMES : [...LEVELS]).filter((l) => l.includes(t));
  } else if (counted && (isSetOp(d.op) || d.op === 'contains')) {
    pool = [];
    for (const [v, n] of counted.values) {
      if (v === null) continue;
      counts.set(v, n);
      if (v.toLowerCase().includes(t)) pool.push(v);
    }
    counts.set(null, counted.null);
  } else pool = suggestsFor(d.key, d.op) ? suggestions.slice() : [];
  const out: Option[] = [];
  const opt = (value: string | null, isTyped: boolean): Option => {
    const o: Option = { kind: 'value', value, selected: d.values.includes(value), typed: isTyped };
    const n = counts.get(value);
    if (n !== undefined) o.count = n;
    return o;
  };
  if (typed !== '' && !pool.includes(typed)) out.push(opt(typed, true));
  for (const v of pool) out.push(opt(v, false));
  if (isSetOp(d.op)) out.push(opt(null, false));
  return out;
}

// ---------------------------------------------------------------------------
// Moving through the stages

/** After a field is chosen. */
export function chooseField(path: string): Draft {
  return { stage: 'op', key: path, text: '' };
}

/**
 * After an operator is chosen. A list operator on a key that already has one of the same kind starts from
 * its values, so that adding is editing that condition; the condition it edits is returned.
 */
export function chooseOp(key: string, op: Op, where: readonly Condition[]): { draft: Draft; editing: Condition | null } {
  const same = where.find((c) => c.key === key && c.op === op);
  if (same && 'values' in same) return { draft: { stage: 'value', key, op, values: same.values.slice(), text: '' }, editing: same };
  return { draft: { stage: 'value', key, op, values: [], text: '' }, editing: null };
}

/** Editing an existing condition opens it at its values. */
export function editDraft(c: Condition): Draft {
  return 'values' in c
    ? { stage: 'value', key: c.key, op: c.op, values: c.values.slice(), text: '' }
    : { stage: 'value', key: c.key, op: c.op, values: [], text: c.value };
}

export function toggleValue(d: Extract<Draft, { stage: 'value' }>, v: string | null): Draft {
  const values = d.values.includes(v) ? d.values.filter((x) => x !== v) : [...d.values, v];
  return { ...d, values, text: '' };
}

/** Backspace in an empty input: a value goes first, then the operator, then the field. */
export function stepBack(d: Draft): Draft | null {
  if (d.stage === 'value') {
    if (d.values.length > 0) return { ...d, values: d.values.slice(0, -1) };
    return { stage: 'op', key: d.key, text: '' };
  }
  if (d.stage === 'op') return { stage: 'field', text: d.key };
  return null;
}

/** The condition a value draft makes, or why it cannot be made yet. */
export function conditionOf(d: Extract<Draft, { stage: 'value' }>, extra?: string | null): { condition: Condition } | { error: string } {
  if (isSetOp(d.op)) {
    const values = d.values.slice();
    if (extra !== undefined && !values.includes(extra)) values.push(extra);
    // Enter with typed text takes that text along with the values already chosen.
    if (extra === undefined && d.text !== '' && !values.includes(d.text)) values.push(d.text);
    if (values.length === 0) return { error: 'Choose or type a value.' };
    return { condition: { key: d.key, op: d.op, values } };
  }
  const value = extra ?? d.text;
  if (value === '') return { error: 'Type a value.' };
  if (family(d.op) === 'lower' || family(d.op) === 'upper') {
    if (d.key === 'level') {
      if (!(LEVELS as readonly string[]).includes(value)) return { error: `A level: ${LEVELS.join(', ')}.` };
    } else if (value.trim() === '' || !Number.isFinite(Number(value))) return { error: 'A number.' };
  }
  return { condition: { key: d.key, op: d.op, value } };
}

/**
 * Puts a condition into the list: in place of the one it edits, else in place of the one in its slot,
 * else at the end. Any other condition in its slot goes, so the rule of one per key and family holds.
 */
export function placeCondition(where: readonly Condition[], next: Condition, editing: Condition | null): Condition[] {
  const at = editing ? where.findIndex((c) => sameSlot(c, editing)) : -1;
  const base = editing ? removeCondition(where.slice(), editing) : where.slice();
  const clash = base.findIndex((c) => sameSlot(c, next));
  if (clash >= 0) {
    base[clash] = next;
    return base;
  }
  if (at < 0) return [...base, next];
  base.splice(Math.min(at, base.length), 0, next);
  return base;
}
