// A local adapter until `state/actions.ts` has a named action for it (see the report): "show these lines"
// closes the view and adds a `contains` condition on the body, as one history step, so that Back returns
// to the view. It writes the frame's `lv` and the query's `w`, so it belongs with the named actions that
// cross owners.

import type { Condition } from '../../api/wire';
import { setCondition } from '../../state/query';
import { addressStore } from '../../state/store';

/** The condition "show these lines" adds: the body contains the pattern's fixed text. */
export function linesCondition(text: string): Condition {
  return { key: 'body', op: 'contains', value: text };
}

/** The page's `contains` condition on the body, which the new one replaces (one per key and family). */
export function replacedCondition(where: readonly Condition[]): Condition | null {
  return where.find((c) => c.key === 'body' && c.op === 'contains') ?? null;
}

export function showPatternLines(text: string): void {
  const s = addressStore();
  s.setMany({ frame: { lv: null }, query: { w: setCondition(s.get().address.w, linesCondition(text)) } });
}
