// The condition "show these lines" adds, and the page's condition it replaces. The writing itself is the
// shared `closeListViewAddingCondition` (one history step, so that Back returns to the view).

import type { Condition } from '../../api/wire';

/** The condition "show these lines" adds: the body contains the pattern's fixed text. */
export function linesCondition(text: string): Condition {
  return { key: 'body', op: 'contains', value: text };
}

/** The page's `contains` condition on the body, which the new one replaces (one per key and family). */
export function replacedCondition(where: readonly Condition[]): Condition | null {
  return where.find((c) => c.key === 'body' && c.op === 'contains') ?? null;
}
