// The page-level explanation of an empty answer (design 3.9): no logs in the range, the conditions matched
// nothing, or this node has never received OpenTelemetry logs. The list and the chart say "nothing here" in
// their own slots; this says why. It is decided from answers only:
//
// 1. The matches of the whole question: the shared total (`useQuestionTotal`), once it covers the window.
// 2. When a question with conditions or text matched nothing: the field names of the range (`fields`, which
//    reads the files of the range). No names and no service condition: the range holds no logs at all.
// 3. When the range holds no logs: the newest record over all time (`useNewestRecord`), which says whether the
//    node ever received any and where its logs are.

import type { Query, Seconds, Window } from '../../api/wire';
import { SERVICE_KEY } from '../../state/actions';

const SERVICE_KEYS = [SERVICE_KEY, 'resource.attributes.service.namespace'];

export function hasServiceCondition(q: Pick<Query, 'where'>): boolean {
  return q.where.some((c) => SERVICE_KEYS.includes(c.key));
}

/**
 * Why a comparison may match nothing: the plugin compares as numbers, and a record whose value is not a
 * number never matches, without a refusal (seen on `qd` with a text field of words). `null` without one.
 */
export function comparisonWords(q: Pick<Query, 'where'>): string | null {
  const compares = q.where.some((c) => c.key !== 'level' && (c.op === 'gt' || c.op === 'gte' || c.op === 'lt' || c.op === 'lte'));
  return compares ? ' A comparison matches only records whose value is a number.' : null;
}

export function isFiltered(q: Pick<Query, 'where' | 'text'>): boolean {
  return q.where.length > 0 || (q.text !== undefined && q.text.value !== '');
}

/** What is known of a count: not yet, a number, or the call failed. */
export type Known = { state: 'unknown' } | { state: 'failed' } | { state: 'known'; n: number };

export interface Signals {
  /** Matches of the whole question; known only once the count covers the whole window. */
  matches: Known;
  /** The count has issues: "nothing" is then "nothing in what could be read". */
  partial: boolean;
  filtered: boolean;
  serviceCondition: boolean;
  /** Field names in the files of the range. */
  rangeNames: Known;
  /** Whether the node ever received logs. */
  ever: 'unknown' | 'received' | 'never' | 'failed';
}

export type Verdict =
  | { kind: 'none' }
  | { kind: 'no-match'; partial: boolean }
  /** The services of the conditions have no logs in the range; whether others have some is not known. */
  | { kind: 'no-service-logs'; partial: boolean }
  | { kind: 'no-logs'; partial: boolean }
  | { kind: 'never' };

/** The field names of the range are needed only when a question with conditions or text matched nothing. */
export function needsRangeNames(s: Pick<Signals, 'matches' | 'filtered'>): boolean {
  return s.matches.state === 'known' && s.matches.n === 0 && s.filtered;
}

/** Whether the range holds no logs at all; `null` while that is not known. */
export function rangeIsEmpty(s: Omit<Signals, 'ever'>): boolean | null {
  if (s.matches.state !== 'known' || s.matches.n > 0) return false;
  if (!s.filtered) return true;
  if (s.rangeNames.state === 'failed') return false;
  if (s.rangeNames.state === 'unknown') return null;
  return s.rangeNames.n === 0 && !s.serviceCondition;
}

/**
 * The field names under the service conditions are none: those services have no logs in the range. The
 * names are asked with the service conditions only, so this says nothing of the other services (L3c: a
 * relative range on a node whose logs ended a day before read "the range holds other logs").
 */
export function servicesAreEmpty(s: Omit<Signals, 'ever'>): boolean {
  return s.matches.state === 'known' && s.matches.n === 0 && s.filtered && s.serviceCondition && s.rangeNames.state === 'known' && s.rangeNames.n === 0;
}

export function verdictOf(s: Signals): Verdict {
  if (s.matches.state !== 'known' || s.matches.n > 0) return { kind: 'none' };
  const empty = rangeIsEmpty(s);
  if (empty === null) return { kind: 'none' };
  if (!empty && servicesAreEmpty(s)) return { kind: 'no-service-logs', partial: s.partial };
  if (!empty) return { kind: 'no-match', partial: s.partial };
  if (s.ever === 'never' && !s.partial) return { kind: 'never' };
  return { kind: 'no-logs', partial: s.partial };
}

/** The range to offer when a question matched nothing: the next preset span, ending where it ends now. */
export function widerSpan(seconds: number, presets: readonly number[]): number | null {
  for (const p of presets) if (p > seconds) return p;
  return null;
}

/**
 * What an empty range offers, from the newest record's time (seconds; `null` while not known):
 * - `newest`: the hour ending at the first whole minute after that record, so the record is in it;
 * - `widen`: the next preset span, keeping the range's end, unless the newest record lies before the range
 *   and the wider range would still start after it: widening cannot reach any record then. When the newest
 *   record lies after the range, older records may still lie before it: widening stays offered.
 */
export function emptyOffers(window: Window, wider: Seconds | null, newestS: number | null): { newest: Window | null; widen: Seconds | null } {
  let newest: Window | null = null;
  let widen = wider;
  if (newestS !== null) {
    const before = Math.floor(newestS / 60) * 60 + 60;
    newest = { after: before - 3600, before };
    if (widen !== null && newestS < window.after && window.before - widen > newestS) widen = null;
  }
  return { newest, widen };
}
