// The rows the list currently holds, shared with the other parts of the page: the fields panel ("fields of
// the N loaded rows"), the record panel (arrow keys move through loaded rows), similar lines, download and
// live mode. The list feature decides how rows load and publishes what it holds; this store only shares it.
// The address keeps owning `rec`; the store only knows which loaded row the record panel shows.

import { useMemo, useSyncExternalStore } from 'react';
import type { RowsAcc } from '../api/parts';
import type { NanosText, Resource, Row, Scope } from '../api/wire';

/** The row under the pointer: its id and its time (what the chart marks). */
export interface Hovered {
  id: string;
  t: NanosText;
}

export interface LoadedRow {
  row: Row;
  /** The row's resource and scope, resolved from the answer's shared lists. */
  resource: Resource;
  scope: Scope;
}

export interface LoadedRows {
  /** The question the rows answer (`PartsSnapshot.key`); `null` when nothing is loaded. */
  key: string | null;
  /** In page order (the list's order: newest first or oldest first). */
  rows: readonly LoadedRow[];
  /** The id of the loaded row the record panel shows, if it is loaded. */
  current: string | null;
  /** Grows on every publish, so that readers can tell two equal-looking lists apart. */
  version: number;
}

const EMPTY: LoadedRows = { key: null, rows: [], current: null, version: 0 };

export class RowsStore {
  private state: LoadedRows = EMPTY;
  private listeners = new Set<() => void>();
  private index = new Map<string, number>();

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): LoadedRows => this.state;

  /** The list publishes what it holds, after each change (a page added, the far end let go). */
  publish(key: string | null, rows: readonly LoadedRow[]): void {
    this.index = new Map(rows.map((r, i) => [r.row.id, i]));
    this.set({ key, rows, version: this.state.version + 1 });
  }

  /** Publishes the accumulation of `rowsSpec` as it is. */
  publishAcc(key: string | null, acc: RowsAcc | null): void {
    this.publish(key, acc ? resolveRows(acc) : []);
  }

  clear(): void {
    this.publish(null, []);
  }

  /** The record panel says which row it shows (or `null`). */
  setCurrent(id: string | null): void {
    if (id !== this.state.current) this.set({ current: id });
  }

  /** The id `delta` rows away from `id` among the loaded rows, or `null` past either end or when not loaded. */
  neighbour(id: string, delta: number): string | null {
    const i = this.index.get(id);
    if (i === undefined) return null;
    return this.state.rows[i + delta]?.row.id ?? null;
  }

  indexOf(id: string): number | null {
    return this.index.get(id) ?? null;
  }

  // The row under the pointer has listeners of its own, so that moving the pointer re-renders only its
  // readers (the chart's mark), never the readers of the rows.
  private hovered: Hovered | null = null;
  private hoverListeners = new Set<() => void>();

  /**
   * The list says which row the pointer is over (or `null`), with its time; the time is looked up among
   * the loaded rows when not given.
   */
  setHovered(id: string | null, t?: NanosText): void {
    if (id === (this.hovered?.id ?? null) && (t === undefined || t === this.hovered?.t)) return;
    if (id === null) this.hovered = null;
    else {
      const time = t ?? this.rowById(id)?.row.t ?? null;
      this.hovered = time === null ? null : { id, t: time };
    }
    for (const l of [...this.hoverListeners]) l();
  }

  /** The hovered row's id and time, or `null`. */
  getHoveredRow = (): Hovered | null => this.hovered;

  getHovered = (): string | null => this.hovered?.id ?? null;

  subscribeHovered = (l: () => void) => {
    this.hoverListeners.add(l);
    return () => this.hoverListeners.delete(l);
  };

  /** The loaded row with an id, if it is loaded. */
  rowById(id: string): LoadedRow | null {
    const i = this.index.get(id);
    return i === undefined ? null : (this.state.rows[i] ?? null);
  }

  private set(patch: Partial<LoadedRows>): void {
    this.state = { ...this.state, ...patch };
    for (const l of [...this.listeners]) l();
  }
}

/** Rows of an accumulation with their resource and scope resolved. */
export function resolveRows(acc: RowsAcc): LoadedRow[] {
  const empty: Scope = { name: '', version: '', attributes: [] };
  return acc.rows.map((row) => ({ row, resource: acc.resources[row.resource] ?? [], scope: acc.scopes[row.scope] ?? empty }));
}

let store: RowsStore | null = null;

export function rowsStore(): RowsStore {
  store ??= new RowsStore();
  return store;
}

/** Everything; re-renders on every publish. */
export function useLoadedRows(): LoadedRows {
  const s = rowsStore();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}

/** Keeps the last selected value, so that an equal result returns the same value and React skips a render. */
function memoSelect<T>(s: RowsStore, select: (s: LoadedRows) => T, equals: (a: T, b: T) => boolean): () => T {
  let has = false;
  let last: T;
  return () => {
    const next = select(s.get());
    if (has && equals(last, next)) return last;
    has = true;
    last = next;
    return next;
  };
}

/**
 * A value derived from the loaded rows; re-renders only when it changes by `equals` (default `Object.is`).
 * `select` should be stable (defined outside the component or memoized).
 */
export function useLoadedRowsSelector<T>(select: (s: LoadedRows) => T, equals: (a: T, b: T) => boolean = Object.is): T {
  const s = rowsStore();
  const getSelected = useMemo(() => memoSelect(s, select, equals), [s, select, equals]);
  return useSyncExternalStore(s.subscribe, getSelected, getSelected);
}

const selectCount = (s: LoadedRows) => s.rows.length;

/** N, the number of loaded rows; re-renders only when N changes. */
export function useLoadedCount(): number {
  return useLoadedRowsSelector(selectCount);
}

const selectCurrent = (s: LoadedRows) => s.current;
const selectVersion = (s: LoadedRows) => s.version;

/** The row the record panel shows, and its neighbours among the loaded rows (for the arrow keys). */
export function useCurrentRow(): { id: string | null; previous: string | null; next: string | null } {
  const id = useLoadedRowsSelector(selectCurrent);
  // Neighbours change when rows are published; the version re-renders this hook then.
  useLoadedRowsSelector(selectVersion);
  const s = rowsStore();
  return { id, previous: id ? s.neighbour(id, -1) : null, next: id ? s.neighbour(id, 1) : null };
}


/** The loaded row the pointer is over, for the chart to mark its instant; `null` when none or not loaded. */
export function useHoveredRow(): LoadedRow | null {
  const s = rowsStore();
  const id = useSyncExternalStore(s.subscribeHovered, s.getHovered, s.getHovered);
  return id === null ? null : s.rowById(id);
}

/** The hovered row's id and time, even when the row is let go from the list; re-renders only its readers. */
export function useHovered(): Hovered | null {
  const s = rowsStore();
  return useSyncExternalStore(s.subscribeHovered, s.getHoveredRow, s.getHoveredRow);
}
