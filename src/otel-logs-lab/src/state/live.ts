// The moment live mode froze the opened fields' counts at (design 3.8): they read "as of 14:03:10" and
// refresh on demand while the list and the chart follow the feed. Live mode sets it (milliseconds, or
// `null` when live mode ends); the fields panel's refresh sets it to now; readers subscribe.

import { useSyncExternalStore } from 'react';

let frozenAt: number | null = null;
const listeners = new Set<() => void>();

export const liveFreeze = {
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

/** The time counts are frozen at, or `null` when they follow the question. */
export function useFrozenAt(): number | null {
  return useSyncExternalStore(liveFreeze.subscribe, liveFreeze.get, liveFreeze.get);
}

// The names the fields panel's local version used, so that its swap is a change of import only.
export const fieldsFreeze = liveFreeze;
export const useFieldsFrozen = useFrozenAt;
