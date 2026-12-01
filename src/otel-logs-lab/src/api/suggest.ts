// The completion of a field's values (`suggest`, R6) as features use it: one view with what a feature needs
// in fields it can read without parsing words. The parts are added by `suggestSpec` (`parts.ts`).

import { useMemo } from 'react';
import { suggestSpec, type PartState, type PartsSnapshot, type SuggestAcc, type SuggestedValue } from './parts';
import { useParts, type PartsView } from './useParts';
import { NO_COMPLETION_KEYS, type Issue, type Seconds, type SuggestRequest } from './wire';

/** The key has no completion: the plugin refuses it (400 `key_not_allowed`), so nothing is asked. */
export function hasNoCompletion(key: string): boolean {
  return NO_COMPLETION_KEYS.includes(key);
}

export interface SuggestView {
  /** The key and term asked; `null` when nothing is asked. */
  key: string | null;
  term: string;
  /** Not asked because the key has no completion (`trace_id`, `span_id`); `values` is then empty. */
  refused: 'no_completion' | null;
  /** The parts' state. A part stopped by its deadline is not an issue; `issues` hold only what to show. */
  state: PartState;
  /** The values so far, each once, newest files first; at most the request's `limit`. */
  values: readonly SuggestedValue[];
  /** More parts are being asked now, by themselves (older files are still being searched). */
  searching: boolean;
  /** There is a continuation: `searching`, or waiting for `continue()` after a stop or the 20-second rule. */
  hasMore: boolean;
  /**
   * The list holds every value of the files of `[completeFrom, before)`: the window's `after` when the
   * question is complete or the list is full; `null` before the first part.
   */
  completeFrom: Seconds | null;
  /** More values match than the list holds, for the whole window: asking further changes nothing ("type more"). */
  full: boolean;
  /** Issues to show (`remote_unavailable`, `source_failed`), added over the parts. */
  issues: Issue[];
  stop(): void;
  continue(): void;
  retry(): void;
}

const NONE: readonly SuggestedValue[] = [];
const noop = () => {};

/**
 * The view of one `suggest` question from its parts. Pure, for tests; `useSuggest` memoizes it on the
 * parts' snapshot so that it can be a stable value.
 */
export function suggestView(request: SuggestRequest | null, parts: PartsSnapshot<SuggestAcc> & Partial<Pick<PartsView<SuggestAcc>, 'stop' | 'continue' | 'retry'>>): SuggestView {
  if (request && hasNoCompletion(request.key))
    return { key: request.key, term: request.term, refused: 'no_completion', state: { kind: 'idle' }, values: NONE, searching: false, hasMore: false, completeFrom: null, full: false, issues: [], stop: noop, continue: noop, retry: noop };
  const data = parts.data;
  const full = data?.full ?? false;
  // A full list is final for the whole window: the runner stops, though the last answer had a continuation.
  const hasMore = parts.hasMore && !full;
  const s = parts.state;
  const searching = hasMore && (s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null) || (s.kind === 'failed' && s.retryAt !== null));
  let completeFrom: Seconds | null = null;
  if (data && parts.window) completeFrom = !hasMore ? parts.window.after : (parts.covered?.after ?? parts.window.before);
  return {
    key: request ? request.key : null,
    term: request?.term ?? '',
    refused: null,
    state: s,
    values: data?.items ?? NONE,
    searching,
    hasMore,
    completeFrom,
    full,
    issues: parts.issues,
    stop: parts.stop ?? noop,
    continue: parts.continue ?? noop,
    retry: parts.retry ?? noop,
  };
}

/**
 * Completes the values of `request.key`; `null` asks nothing. A changed request (another term) is a new
 * question: answers to the older one are dropped. `trace_id` and `span_id` are refused here, without a
 * request (`refused`).
 */
export function useSuggest(request: SuggestRequest | null): SuggestView {
  const asked = request && !hasNoCompletion(request.key) ? request : null;
  const parts = useParts(suggestSpec, asked);
  return useMemo(() => suggestView(request, parts), [request, parts]);
}
