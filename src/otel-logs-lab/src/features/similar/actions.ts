// The condition "show these lines" adds, and the page's condition it replaces. The writing itself is the
// shared `closeListViewAddingCondition` (one history step, so that Back returns to the view).

import type { Condition } from '../../api/wire';

/**
 * The condition "show these lines" adds: the message's field (`body`, or a map body's message leaf)
 * contains the pattern's fixed text.
 */
export function linesCondition(key: string, text: string): Condition {
  return { key, op: 'contains', value: text };
}

/** The page's `contains` condition on that field, which the new one replaces (one per key and family). */
export function replacedCondition(where: readonly Condition[], key: string): Condition | null {
  return where.find((c) => c.key === key && c.op === 'contains') ?? null;
}
