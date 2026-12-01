// What other features may ask of the list while it is shown: live mode adds rows at the head and needs to
// know whether the view is at the head (design 3.8); "go to time" and the chart open the list at a place.
// The mounted list registers itself; with no list shown every call is a no-op.

import type { LoadedRow } from '../../state/rows';
import type { Order } from './session';

export interface ListState {
  /** The question the rows answer (the same key the store of loaded rows carries). */
  key: string;
  order: Order;
  /** The row at the top: the newest when newest first. Live mode asks from its time. */
  head: LoadedRow | null;
  /**
   * The view shows the head, and the head is the newest end of the range (nothing above it was let go): new
   * rows can go in at once. When false, live mode keeps them behind "N new lines".
   */
  atHead: boolean;
}

export interface ListImpl {
  state(): ListState;
  addAtHead(rows: readonly LoadedRow[]): number;
  goToHead(): void;
  goTo(anchor: string): void;
}

class ListHandle {
  private impl: ListImpl | null = null;
  private listeners = new Set<() => void>();

  /** The list's state, or `null` when no list is shown. */
  current(): ListState | null {
    return this.impl?.state() ?? null;
  }

  /**
   * Rows newer than the head, newest first, added at the top by identity and marked as new. Returns how many
   * were not held yet. When the view was at the head, it stays there and shows them.
   */
  addAtHead(rows: readonly LoadedRow[]): number {
    return this.impl?.addAtHead(rows) ?? 0;
  }

  /** Back to the head of the range; loads it again if it was let go. */
  goToHead(): void {
    this.impl?.goToHead();
  }

  /** Opens the list at a row id or `t:<nanoseconds>` (writes the list's `anchor`). */
  goTo(anchor: string): void {
    this.impl?.goTo(anchor);
  }

  /** Called when `current()` may have changed: rows added or let go, the view reaching or leaving the head. */
  subscribe(l: () => void): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  register(impl: ListImpl): () => void {
    this.impl = impl;
    this.notify();
    return () => {
      if (this.impl === impl) this.impl = null;
      this.notify();
    };
  }

  notify(): void {
    for (const l of [...this.listeners]) l();
  }
}

export const listHandle = new ListHandle();
