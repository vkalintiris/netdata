// What other features may ask of the list while it is shown: live mode adds rows at their place by time
// (or at a high rate replaces the head), fills the line at the list's top and needs to know whether the view is at the head (design 3.8); "go to
// time" and the chart open the list at a place. The mounted list registers itself; with no list shown every
// call is a no-op.

import { useSyncExternalStore } from 'react';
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
   * rows show at once. When false, live mode keeps them behind "N new lines".
   */
  atHead: boolean;
  /** Rows at the top were let go (the bound of 5,000): rows newer than `head` are not held and not added. */
  topLetGo: boolean;
}

/** The line at the list's top that live mode fills: one line high, with at most one action. */
export interface TopLine {
  text: string;
  action?: { label: string; run: () => void };
  /** Said as a warning (a failed poll). */
  failed?: boolean;
}

export interface ListImpl {
  state(): ListState;
  add(rows: readonly LoadedRow[]): number;
  replaceHead(rows: readonly LoadedRow[]): boolean;
  goToHead(): void;
  goTo(anchor: string): void;
}

class ListHandle {
  private impl: ListImpl | null = null;
  private listeners = new Set<() => void>();
  private line: TopLine | null = null;
  private lineListeners = new Set<() => void>();

  /** The list's state, or `null` when no list is shown. */
  current(): ListState | null {
    return this.impl?.state() ?? null;
  }

  /**
   * Rows merged into the held rows at their place by time, by identity, and marked new. Give them in the
   * order of a forward walk (oldest first): among rows of one instant the later one counts as later. A row
   * older than everything held, or newer than a head that was let go, is outside the list and not added;
   * rows already held are dropped. When the view was at the head, it stays there and shows the new rows;
   * rows inserted above the view do not move it. Returns how many were added.
   */
  add(rows: readonly LoadedRow[]): number {
    return this.impl?.add(rows) ?? 0;
  }

  /**
   * Live mode at a high rate: the list lets go of every row it holds and shows `rows` (newest first, as a
   * backward page gives them) as its newest end. Scrolling down then loads from the oldest of them, so
   * nothing is missing below. Rows the list did not hold are marked new, as `add` marks them.
   *
   * - The view goes to the head, also when it was further down (the rows it showed are let go).
   * - The place in the address becomes the start of the range (no `anchor`).
   * - The cursor stays on its row when that row is among `rows`; otherwise it is cleared.
   * - The open record stays open; its row is marked when it is among `rows`.
   *
   * Returns false and changes nothing when no list is shown, the list is oldest first, or `rows` is empty.
   */
  replaceHead(rows: readonly LoadedRow[]): boolean {
    return this.impl?.replaceHead(rows) ?? false;
  }

  /** The former form: rows newest first. It now merges by time as `add` does. */
  addAtHead(rows: readonly LoadedRow[]): number {
    return this.add([...rows].reverse());
  }

  /** Back to the head of the range; loads it again if it was let go. */
  goToHead(): void {
    this.impl?.goToHead();
  }

  /** Opens the list at a row id or `t:<nanoseconds>` (writes the list's `anchor`, as `openListAt` does). */
  goTo(anchor: string): void {
    this.impl?.goTo(anchor);
  }

  /** Fills (or with `null` empties) the line at the list's top: "up to date as of 20:06:10", "3 new lines". */
  setTopLine(line: TopLine | null): void {
    if (line === this.line) return;
    this.line = line;
    for (const l of [...this.lineListeners]) l();
  }

  topLine = (): TopLine | null => this.line;

  subscribeTopLine = (l: () => void): (() => void) => {
    this.lineListeners.add(l);
    return () => this.lineListeners.delete(l);
  };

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

export function useTopLine(): TopLine | null {
  return useSyncExternalStore(listHandle.subscribeTopLine, listHandle.topLine, listHandle.topLine);
}
