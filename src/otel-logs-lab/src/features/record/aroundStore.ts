// The lines the view around a record holds, shared with the record panel inside this feature: the panel's
// Previous and Next walk them while the view is open, and a line opened from the view is shown at once,
// without asking `record`.

import { useSyncExternalStore } from 'react';
import type { RecordView } from '../../api/record';
import type { LoadedRow } from '../../state/rows';

export interface AroundLines {
  /** The record the view is around; `null` while no view is open. */
  centre: string | null;
  /** The source the view shows (`k8s.pod.name` … `service`); `null` before the view has chosen it. */
  source: string | null;
  /** Oldest first, the centre among them. */
  rows: readonly LoadedRow[];
  /**
   * The view's own `record` call for its centre, when the page held no row of it (a link). The panel, open on
   * the same record, shows this answer instead of asking again.
   */
  asked: { id: string; view: RecordView } | null;
}

const EMPTY: AroundLines = { centre: null, source: null, rows: [], asked: null };

class AroundStore {
  private state: AroundLines = EMPTY;
  private index = new Map<string, number>();
  private listeners = new Set<() => void>();

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): AroundLines => this.state;

  publish(centre: string | null, source: string | null, rows: readonly LoadedRow[]): void {
    if (centre === this.state.centre && source === this.state.source && rows === this.state.rows) return;
    this.index = new Map();
    for (let i = 0; i < rows.length; i++) this.index.set(rows[i]!.row.id, i);
    this.state = { ...this.state, centre, source, rows };
    this.notify();
  }

  /** The view's `record` call for its centre (`null`: it asks none). */
  publishAsked(asked: { id: string; view: RecordView } | null): void {
    const was = this.state.asked;
    if (was === asked || (was && asked && was.id === asked.id && was.view === asked.view)) return;
    this.state = { ...this.state, asked };
    this.notify();
  }

  clear(): void {
    this.publish(null, null, []);
    this.publishAsked(null);
  }

  private notify(): void {
    for (const l of [...this.listeners]) l();
  }

  rowById(id: string): LoadedRow | null {
    const i = this.index.get(id);
    return i === undefined ? null : (this.state.rows[i] ?? null);
  }

  /** The id `delta` lines away from `id`, or `null` past either end or when the view does not hold it. */
  neighbour(id: string, delta: number): string | null {
    const i = this.index.get(id);
    if (i === undefined) return null;
    return this.state.rows[i + delta]?.row.id ?? null;
  }
}

let store: AroundStore | null = null;

export function aroundStore(): AroundStore {
  store ??= new AroundStore();
  return store;
}

export function useAroundLines(): AroundLines {
  const s = aroundStore();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}
