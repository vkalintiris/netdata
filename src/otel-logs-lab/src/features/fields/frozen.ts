// Live mode freezes the counts of the opened fields (design 3.8): they read "as of 14:03:10" and refresh on
// demand, while the list and the chart follow the feed. The live feature sets the time of freezing here
// (milliseconds), or `null` when live mode ends; the panel's refresh sets it to now.
//
// Kept in this directory until a shared home exists (see the fields report).

import { useSyncExternalStore } from 'react';

let frozenAt: number | null = null;
const listeners = new Set<() => void>();

export const fieldsFreeze = {
  get: (): number | null => frozenAt,
  set(at: number | null): void {
    if (at === frozenAt) return;
    frozenAt = at;
    for (const l of [...listeners]) l();
  },
  subscribe(l: () => void): () => void {
    listeners.add(l);
    return () => listeners.delete(l);
  },
};

/** The time the opened fields' counts are frozen at, or `null` when they follow the question. */
export function useFieldsFrozen(): number | null {
  return useSyncExternalStore(fieldsFreeze.subscribe, fieldsFreeze.get, fieldsFreeze.get);
}
