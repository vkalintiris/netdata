// The condition builder's logic (design 3.2), apart from React so that it can be tested whole: a draft goes
// from a field name to an operator to values, and is placed into the conditions keeping one condition per
// key and family (a clash opens the existing condition for editing).

import type { SuggestedValue } from '../../api/parts';
import { hasNoCompletion } from '../../api/suggest';
import { LEVELS, type Condition, type FieldInfo, type Issue, type Op, type ValueKind } from '../../api/wire';
import { plural } from '../../lib/coverage';
import { numberOf } from '../../lib/number';
import { fieldLevel, isQueryKey, shortName, type FieldLevel } from '../../lib/fieldpath';
import { family, operatorsFor, sameSlot, withOperator } from '../../state/query';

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
  | { kind: 'value'; value: string | null; selected: boolean; typed: boolean; count?: number; cut?: boolean };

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

/**
 * The kinds of a key's values as `fields` reports them; none for a key it does not list. Values are text on
 * the wire, so only the reported kinds say whether comparing as numbers makes sense.
 */
export function kindsOf(key: string, fields: readonly FieldInfo[]): ValueKind[] {
  return fields.find((x) => x.key === key)?.kinds ?? [];
}

export function opOptions(key: string, kinds: readonly ValueKind[], text: string): Option[] {
  const t = text.trim().toLowerCase();
  return operatorsFor(key, kinds)
    .filter((op) => t === '' || OP_WORDS[op].includes(t) || op.includes(t))
    .map((op) => ({ kind: 'op', op }));
}

/**
 * The note under a comparison: the plugin compares as numbers whatever the field's kind. A word is refused
 * (`invalid_number`); a number matches only the records whose value is a number, so a text field of words
 * gives no line and no refusal.
 */
export function comparisonNote(key: string, op: Op): string | null {
  if (key === 'level' || isSetOp(op) || op === 'contains' || op === 'regex') return null;
  return 'Compared as numbers: type a number. Records whose value is not a number never match.';
}

/** Keys whose values are completed from a fixed list or not at all, so that no `suggest` is asked. */
export function suggestsFor(key: string, op: Op): boolean {
  if (key === 'level' || hasNoCompletion(key)) return false;
  return isSetOp(op) || op === 'contains';
}

const LEVEL_NAMES: string[] = [...LEVELS, 'unknown'];

/** The values of a field that is open in the fields panel, with their exact counts (`useCountedValues`). */
export interface Counted {
  values: readonly [string | null, number][];
  null: number;
  /** Some values were not counted (`truncated`, or `uncounted > 0`): the suggestions complete the list. */
  partial?: boolean;
}

/** Counted values offered at most, the most frequent first: a field can have thousands. */
export const COUNTED_OPTIONS_LIMIT = 50;

/** More counted values contain the text than are offered: "type more". */
export function countedOverflow(counted: Counted, text: string): boolean {
  const t = text.toLowerCase();
  let n = 0;
  for (const [v] of counted.values) if (v !== null && v.toLowerCase().includes(t) && ++n > COUNTED_OPTIONS_LIMIT) return true;
  return false;
}

/** The counted values of an open field in the builder's terms. */
export function countedOf(c: { values: readonly [string | null, number][]; null: number; truncated: boolean; uncounted: number }): Counted {
  return { values: c.values, null: c.null, partial: c.truncated || c.uncounted > 0 };
}

/**
 * Values to offer: the typed text first when it is not offered otherwise; then the counted values when the
 * field is open, and the suggestions when it is not or its counts are partial (or the levels); then "no
 * value" for the list operators. A suggestion that is only the start of longer values (`cut`) is never
 * offered for a list operator: no record has it as its value; `contains` takes it as text.
 */
export function valueOptions(d: Extract<Draft, { stage: 'value' }>, suggestions: readonly SuggestedValue[], counted: Counted | null = null): Option[] {
  const typed = d.text;
  const t = typed.toLowerCase();
  const counts = new Map<string | null, number>();
  const pool: SuggestedValue[] = [];
  const seen = new Set<string>();
  const add = (value: string, cut: boolean) => {
    if (seen.has(value)) return;
    seen.add(value);
    pool.push({ value, cut });
  };
  const completes = isSetOp(d.op) || d.op === 'contains';
  if (d.key === 'level') {
    // `unknown` and "no value" only in the lists (2.1, R2).
    for (const l of isSetOp(d.op) ? LEVEL_NAMES : LEVELS) if (l.includes(t)) add(l, false);
  } else {
    if (counted && completes) {
      let offered = 0;
      for (const [v, n] of counted.values) {
        if (v === null) continue;
        counts.set(v, n);
        if (offered < COUNTED_OPTIONS_LIMIT && v.toLowerCase().includes(t)) {
          add(v, false);
          offered++;
        }
      }
      counts.set(null, counted.null);
    }
    if ((!counted || counted.partial) && suggestsFor(d.key, d.op))
      for (const s of suggestions) if (!s.cut || d.op === 'contains') add(s.value, s.cut);
  }
  const out: Option[] = [];
  const opt = (value: string | null, isTyped: boolean, cut = false): Option => {
    const o: Option = { kind: 'value', value, selected: d.values.includes(value), typed: isTyped };
    const n = counts.get(value);
    if (n !== undefined) o.count = n;
    if (cut) o.cut = true;
    return o;
  };
  // The typed text comes first, so that Enter takes what was typed; a suggestion equal to it stands there.
  if (typed !== '' && !seen.has(typed)) out.push(opt(typed, true));
  const exact = pool.find((v) => v.value === typed && !v.cut);
  if (exact) out.push(opt(exact.value, false));
  for (const v of pool) if (v !== exact) out.push(opt(v.value, false, v.cut));
  if (isSetOp(d.op)) out.push(opt(null, false));
  return out;
}

/** What the issues of a value search leave out, in one line; `null` when nothing. */
export function missingWords(issues: readonly Issue[]): string | null {
  let remote = 0;
  let failed = 0;
  for (const i of issues) {
    if (i.kind === 'remote_unavailable') remote += i.files;
    else if (i.kind === 'source_failed') failed += i.files;
  }
  const parts: string[] = [];
  if (remote > 0) parts.push(`${plural(remote, 'file')} in remote storage ${remote === 1 ? 'was' : 'were'} not searched`);
  if (failed > 0) parts.push(`${plural(failed, 'file')} could not be read`);
  return parts.length > 0 ? `Some values may be missing: ${parts.join('; ')}.` : null;
}

// ---------------------------------------------------------------------------
// Moving through the stages

/** After a field is chosen. */
export function chooseField(path: string): Draft {
  return { stage: 'op', key: path, text: '' };
}

/**
 * After an operator is chosen. When another condition holds the key and the operator's family, the draft
 * edits that condition under the chosen operator with its values kept (`clash`), so that a second condition
 * of a family never replaces the first unseen. The condition being edited already (`editing`) is no clash:
 * its values are kept under the new operator.
 */
export function chooseOp(key: string, op: Op, where: readonly Condition[], editing: Condition | null = null): { draft: Draft; editing: Condition | null; clash: boolean } {
  const slot = (c: Condition) => c.key === key && family(c.op) === family(op);
  const existing = where.find((c) => slot(c) && !(editing && sameSlot(c, editing)));
  if (existing) return { draft: editDraft(withOperator(existing, op)), editing: existing, clash: true };
  if (editing && slot(editing)) return { draft: editDraft(withOperator(editing, op)), editing, clash: false };
  return { draft: { stage: 'value', key, op, values: [], text: '' }, editing, clash: false };
}

/** The line that says a clash opened the existing condition for editing. */
export function clashWords(key: string): string {
  return `${shortName(key)} already has a condition of this kind: editing it.`;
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
    } else if (numberOf(value) === null) return { error: 'Type a number: a comparison needs one (such as 42 or 1.5).' };
  }
  return { condition: { key: d.key, op: d.op, value } };
}
