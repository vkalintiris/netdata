// The page-level explanation of an empty answer (design 3.9): no logs in the range, the conditions matched
// nothing, or this node has never received OpenTelemetry logs. The list and the chart say "nothing here" in
// their own slots; this says why. It is decided from answers only:
//
// 1. The matches of the whole question, from the counted values of `level`. Those counts leave out the
//    conditions on `level` itself (design 2.4), so the conditions on `level` are applied here to the counts
//    per level; every record has exactly one level.
// 2. When a question with conditions or text matched nothing: the field names of the range (`fields`, which
//    reads the files of the range). No names and no service condition: the range holds no logs at all.
// 3. When the range holds no logs: the field names of all time (`fields` over a window from 1970 with a
//    limit of 1). No names: the node has never received logs.

import type { Condition, Query } from '../../api/wire';
import { levelRank } from '../../lib/level';

export interface LevelCounts {
  matches: number;
  null: number;
  values: readonly (readonly [string | null, number])[];
}

function testLevel(c: Condition, value: string | null): boolean {
  switch (c.op) {
    case 'in':
      return c.values.includes(value);
    case 'not_in':
      return !c.values.includes(value);
    case 'contains':
      return value !== null && value.toLowerCase().includes(c.value.toLowerCase());
    case 'regex':
      if (value === null) return false;
      try {
        return new RegExp(`^(?:${c.value})$`).test(value);
      } catch {
        return false;
      }
    default: {
      // The comparisons match recognised levels only (design 2.5).
      const r = value === null ? null : levelRank(value);
      const b = levelRank(c.value);
      if (r === null || b === null) return false;
      return c.op === 'gt' ? r > b : c.op === 'gte' ? r >= b : c.op === 'lt' ? r < b : r <= b;
    }
  }
}

/** Records that match the whole query, given the counts of `level` under the query without `level`'s conditions. */
export function matchesOfQuery(counts: LevelCounts, where: readonly Condition[]): number {
  const own = where.filter((c) => c.key === 'level');
  if (own.length === 0) return counts.matches;
  const keep = (v: string | null) => own.every((c) => testLevel(c, v));
  let n = keep(null) ? counts.null : 0;
  for (const [v, count] of counts.values) if (v !== null && keep(v)) n += count;
  return n;
}

const SERVICE_KEYS = ['resource.attributes.service.name', 'resource.attributes.service.namespace'];

export function hasServiceCondition(q: Pick<Query, 'where'>): boolean {
  return q.where.some((c) => SERVICE_KEYS.includes(c.key));
}

export function isFiltered(q: Pick<Query, 'where' | 'text'>): boolean {
  return q.where.length > 0 || (q.text !== undefined && q.text.value !== '');
}

/** What is known of a count: not yet, a number, or the call failed. */
export type Known = { state: 'unknown' } | { state: 'failed' } | { state: 'known'; n: number };

export interface Signals {
  /** Matches of the whole question; known only when its statistics are complete (with or without issues). */
  matches: Known;
  /** Some files could not be read: "nothing" is then "nothing in what could be read". */
  partial: boolean;
  filtered: boolean;
  serviceCondition: boolean;
  /** Field names in the files of the range. */
  rangeNames: Known;
  /** Field names over all time. */
  everNames: Known;
}

export type Verdict =
  | { kind: 'none' }
  | { kind: 'no-match'; partial: boolean }
  | { kind: 'no-logs'; partial: boolean }
  | { kind: 'never' };

/** The field names of the range are needed only when a question with conditions or text matched nothing. */
export function needsRangeNames(s: Pick<Signals, 'matches' | 'filtered'>): boolean {
  return s.matches.state === 'known' && s.matches.n === 0 && s.filtered;
}

/** Whether the range holds no logs at all; `null` while that is not known. */
export function rangeIsEmpty(s: Signals): boolean | null {
  if (s.matches.state !== 'known' || s.matches.n > 0) return false;
  if (!s.filtered) return true;
  if (s.rangeNames.state === 'failed') return false;
  if (s.rangeNames.state === 'unknown') return null;
  return s.rangeNames.n === 0 && !s.serviceCondition;
}

export function verdictOf(s: Signals): Verdict {
  if (s.matches.state !== 'known' || s.matches.n > 0) return { kind: 'none' };
  const empty = rangeIsEmpty(s);
  if (empty === null) return { kind: 'none' };
  if (!empty) return { kind: 'no-match', partial: s.partial };
  if (s.everNames.state === 'known' && s.everNames.n === 0 && !s.partial) return { kind: 'never' };
  return { kind: 'no-logs', partial: s.partial };
}

/** The range to offer when a question matched nothing: the next preset span, ending where it ends now. */
export function widerSpan(seconds: number, presets: readonly number[]): number | null {
  for (const p of presets) if (p > seconds) return p;
  return null;
}
