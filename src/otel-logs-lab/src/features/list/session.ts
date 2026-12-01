// One question of the list: the rows it holds and the two feeders that load them (design 3.5, 3.9).
//
// A feeder is one `rows` question of `parts`, walking away from the list at one end: at the bottom it walks
// in the list's order, at the top against it. It starts at an anchor (the instant or row the list opens at,
// or the row at its end of the list) and continues with `more()`. When the far end of the list was let go,
// or when a feeder has handed over many rows, it is asked again, anchored at the row now at its end: the
// runner's accumulation would otherwise keep every row it ever loaded.
//
// The session is plain data with no React in it; `useListSession` drives it with `useParts`, and the tests
// drive it with `PartsRunner`.

import type { PartState, RowsAcc } from '../../api/parts';
import { questionKey } from '../../api/parts';
import { type Direction, type Query, type RowsRequest } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import { wireAnchor, type Start } from './anchor';
import { MAX_ROWS, RowWindow, otherSide, type Side } from './window';

export type Order = 'newest' | 'oldest';

/** What a feeder view must carry; `useParts` and `PartsRunner` snapshots both do. */
export interface FeederView {
  key: string | null;
  state: PartState;
  data: RowsAcc | null;
  hasMore: boolean;
}

export interface SessionOptions {
  max?: number;
  /** Rows per page (the plugin takes at most 500). */
  limit?: number;
  maxBytes?: number;
  /** A feeder that has handed over this many rows is asked again from the list's end instead of `more()`. */
  reanchorAfter?: number;
}

export const PAGE_ROWS = 200;
export const PAGE_BYTES = 2 * 1024 * 1024;
export const REANCHOR_AFTER = 1000;

interface Feeder {
  request: RowsRequest | null;
  key: string | null;
  /** Rows of the current question's accumulation already handed to the window. */
  consumed: number;
  /** Rows found before the current search began (for "37 found"). */
  base: number;
  /** `consumed` when `more()` was last asked: the page renders may ask again before its answer moves on. */
  moreAt: number | null;
  /** An instant anchor is inclusive both ways: the top leaves the rows of that instant to the bottom. */
  skipAt: string | null;
}

/** How the record of an id anchor came back. */
export type AnchorRecord = { kind: 'found'; row: LoadedRow } | { kind: 'gone' } | { kind: 'failed'; message: string };

export type Demand = 'more' | 'asked' | 'none';

export function directionOf(side: Side, order: Order): Direction {
  // Newest first: the bottom walks back in time, the top forward; oldest first is the mirror.
  if (order === 'newest') return side === 'bottom' ? 'backward' : 'forward';
  return side === 'bottom' ? 'forward' : 'backward';
}

export function isAtRest(state: PartState): boolean {
  return state.kind === 'complete' || state.kind === 'incomplete';
}

export class ListSession {
  readonly window: RowWindow;
  readonly limit: number;
  private readonly maxBytes: number;
  private readonly reanchorAfter: number;
  private readonly feeders: Record<Side, Feeder>;
  /** Rows at the top wait until the middle is placed, so that the list opens at its anchor. */
  private seeded: boolean;
  anchorRecord: AnchorRecord | null = null;
  /** The first row placed below the anchor: the row the view opens at. */
  pivot: string | null = null;
  /** Ids added by live mode, shown as new. */
  readonly fresh = new Set<string>();
  /** Grows on every change the page must render. */
  version = 0;
  private listeners = new Set<() => void>();

  constructor(
    readonly key: string,
    readonly query: Query,
    readonly order: Order,
    readonly start: Start,
    opts: SessionOptions = {},
  ) {
    this.window = new RowWindow(opts.max ?? MAX_ROWS);
    this.limit = opts.limit ?? PAGE_ROWS;
    this.maxBytes = opts.maxBytes ?? PAGE_BYTES;
    this.reanchorAfter = opts.reanchorAfter ?? REANCHOR_AFTER;
    const idle = (): Feeder => ({ request: null, key: null, consumed: 0, base: 0, moreAt: null, skipAt: null });
    this.feeders = { top: idle(), bottom: idle() };
    this.seeded = start.kind === 'end';
    if (start.kind === 'end') {
      // The list opens at the end its order starts from: nothing above it but what live mode adds.
      this.window.reachEnd('top');
      this.ask('bottom');
    } else {
      this.ask('bottom');
      this.ask('top');
      if (start.kind === 'time') this.feeders.top.skipAt = start.ns;
    }
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  getVersion = (): number => this.version;

  private changed(): void {
    this.version++;
    for (const l of [...this.listeners]) l();
  }

  request(side: Side): RowsRequest | null {
    return this.feeders[side].request;
  }

  direction(side: Side): Direction {
    return directionOf(side, this.order);
  }

  /** Rows found by the side's current search, for the line of a rare search. */
  found(side: Side, view: FeederView): number {
    const f = this.feeders[side];
    if (view.key !== f.key || !view.data) return 0;
    return view.data.rows.length - f.base;
  }

  /** Whether the view belongs to the side's current question. */
  current(side: Side, view: FeederView): boolean {
    return view.key !== null && view.key === this.feeders[side].key;
  }

  /** The record of an id anchor arrived (or is gone, or failed): the middle of the list is placed. */
  seedRecord(r: AnchorRecord): void {
    if (this.start.kind !== 'id' || this.anchorRecord) return;
    this.anchorRecord = r;
    if (r.kind === 'found') this.place('bottom', [r.row]);
    this.seeded = true;
    this.changed();
  }

  /** Hands the new rows of a feeder to the window. Returns whether anything changed. */
  consume(side: Side, view: FeederView): boolean {
    const f = this.feeders[side];
    if (!f.request || view.key !== f.key) return false;
    let changed = false;
    if (!this.seeded) {
      // An instant anchor is placed by the bottom's first part, or by its failure.
      const placed = side === 'bottom' && this.start.kind === 'time' && (view.data !== null || view.state.kind === 'failed' || isAtRest(view.state));
      if (!placed) return false;
      this.seeded = true;
      changed = true;
    }
    const rows = view.data?.rows ?? [];
    if (rows.length > f.consumed) {
      const acc = view.data!;
      const walk: LoadedRow[] = [];
      for (let i = f.consumed; i < rows.length; i++) {
        const row = rows[i]!;
        if (f.skipAt !== null && row.t === f.skipAt) continue;
        walk.push({ row, resource: acc.resources[row.resource] ?? [], scope: acc.scopes[row.scope] ?? { name: '', version: '', attributes: [] } });
      }
      f.consumed = rows.length;
      this.place(side, walk);
      changed = true;
    }
    if (isAtRest(view.state) && !view.hasMore && !this.window.ends[side]) {
      this.window.reachEnd(side);
      changed = true;
    }
    if (changed) this.changed();
    return changed;
  }

  /**
   * The view nears this side. Asks a new question (anchored at the row at this end) when the side has none,
   * returns `more` when the side's question rests on a full page, and does nothing while a part loads, waits
   * for "continue" (the 20-second rule) or failed: only the user goes on from there.
   */
  demand(side: Side, view: FeederView): Demand {
    if (this.window.ends[side] || !this.seeded) return 'none';
    const f = this.feeders[side];
    if (!f.request) {
      if (!this.window.edge(side)) return 'none';
      this.ask(side);
      this.changed();
      return 'asked';
    }
    if (view.key !== f.key || !isAtRest(view.state) || !view.hasMore || f.moreAt === f.consumed) return 'none';
    if (f.consumed >= this.reanchorAfter && this.window.edge(side)) {
      this.ask(side);
      this.changed();
      return 'asked';
    }
    f.base = f.consumed;
    f.moreAt = f.consumed;
    return 'more';
  }

  /**
   * Live mode: rows newer than the head, in page order (newest first), added at the top by identity.
   * Returns how many were not held yet.
   */
  addAtHead(rows: readonly LoadedRow[]): number {
    const walk = rows.filter((lr) => !this.window.has(lr.row.id)).reverse();
    const r = this.window.add('top', walk);
    for (const lr of walk) if (this.window.has(lr.row.id)) this.fresh.add(lr.row.id);
    if (r.dropped > 0) this.reset('bottom');
    if (r.added > 0) this.changed();
    return r.added;
  }

  private place(side: Side, walk: LoadedRow[]): void {
    const r = this.window.add(side, walk);
    if (this.pivot === null && side === 'bottom' && this.start.kind !== 'end' && r.added > 0) this.pivot = walk.find((lr) => this.window.has(lr.row.id))!.row.id;
    if (r.dropped > 0) this.reset(otherSide(side));
  }

  /** A side whose rows were let go starts afresh, from the row now at that end, when the view returns. */
  private reset(side: Side): void {
    this.feeders[side] = { request: null, key: null, consumed: 0, base: 0, moreAt: null, skipAt: null };
  }

  /** Asks a side's question: from the session's start the first time, then from the row at its end. */
  private ask(side: Side): void {
    const edge = this.window.edge(side);
    const anchor = edge ? { id: edge.row.id } : wireAnchor(this.start);
    const request: RowsRequest = {
      op: 'rows',
      query: this.query,
      limit: this.limit,
      direction: this.direction(side),
      max_bytes: this.maxBytes,
    };
    if (anchor) request.anchor = anchor;
    this.feeders[side] = { request, key: questionKey('rows', request), consumed: 0, base: 0, moreAt: null, skipAt: null };
  }
}
