// The density of the list (design 3.10), kept in this browser. The list reads it with `useDensity()`; the
// page also writes it on <html> as `data-density`, for styles that need no React.

import { useSyncExternalStore } from 'react';
import type { KeyValue } from './saved';

export type Density = 'comfortable' | 'compact';
export const DENSITY_KEY = 'otel-logs-lab.density';

export class DensityStore {
  private value: Density | null = null;
  private listeners = new Set<() => void>();

  constructor(private readonly storage: () => KeyValue | null) {}

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  /** Read lazily, so that importing the module touches no storage. */
  get = (): Density => {
    if (this.value === null) {
      let v: string | null = null;
      try {
        v = this.storage()?.getItem(DENSITY_KEY) ?? null;
      } catch {
        // Blocked storage: the default.
      }
      this.value = v === 'compact' ? 'compact' : 'comfortable';
    }
    return this.value;
  };

  set(d: Density): void {
    if (d === this.get()) return;
    this.value = d;
    try {
      this.storage()?.setItem(DENSITY_KEY, d);
    } catch {
      // Storage may be blocked or full; the choice then lasts for this visit.
    }
    for (const l of [...this.listeners]) l();
  }
}

let store: DensityStore | null = null;

export function densityStore(): DensityStore {
  store ??= new DensityStore(() => (typeof localStorage === 'undefined' ? null : localStorage));
  return store;
}

export function useDensity(): Density {
  const s = densityStore();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}
