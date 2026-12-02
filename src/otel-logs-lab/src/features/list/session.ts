// One question of the list: the rows it holds and the two feeders that load them (design 3.5, 3.9).
//
// A feeder is one `rows` question of `parts`, walking away from the list at one end: at the bottom it walks
// in the list's order, at the top against it. It starts at the list's anchor (inclusive at the bottom,
// exclusive at the top, so that the anchor's rows come once) or at the row now at its end of the list, and
// continues with `more()`. Each part is handed over (`take(forgetRows)`), so the window is the only copy of
// the rows. When the far end of the list is let go, that end's feeder is dropped and asked again, from the
// row then at that end, when the view returns.
//
// The session is plain data with no React in it; `useListSession` drives it, and the tests drive it with
// `PartsRunner`.

import type { PartState, RowsAcc } from '../../api/parts';
import { questionKey } from '../../api/parts';
import type { Anchor, Direction, Issue, Query, RowsRequest } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import type { Start } from './anchor';
import { MAX_ROWS, RowWindow, otherSide, type Side } from './window';

export type Order = 'newest' | 'oldest';

/** What a feeder view must carry; `PartsRunner` snapshots do. */
export interface FeederView {
  key: string | null;
  state: PartState;
  data: RowsAcc | null;
  hasMore: boolean;
  issues: readonly Issue[];
}

/** Hands a feeder's rows over and forgets them in the runner (`PartsRunner.take(forgetRows)`). */
export type Take = () => { key: string; data: RowsAcc } | null;

export interface SessionOptions {
  max?: number;
  /** Rows per page (the plugin takes at most 500). */
  limit?: number;
  maxBytes?: number;
  /**
   * Opens with these rows already held (a zoom keeps the rows that fall in the new range); nothing is asked
   * until the view nears an end, and `pivot` is the row the view keeps at its top.
   */
  keep?: { rows: readonly LoadedRow[]; pivot: string | null };
}

export const PAGE_ROWS = 200;
export const PAGE_BYTES = 2 * 1024 * 1024;

interface Feeder {
  request: RowsRequest | null;
  key: string | null;
  /** Rows of the current question handed to the window. */
  consumed: number;
  /** Rows found before the current search began (for "37 found"). */
  base: number;
  /** `consumed` when `more()` was last asked: renders may ask again before its answer moves on. */
  moreAt: number | null;
  /** Asked from the list's start anchor (not from a row at an end). */
  fromStart: boolean;
}

export type Demand = 'more' | 'asked' | 'none';

export function directionOf(side: Side, order: Order): Direction {
  // Newest first: the bottom walks back in time, the top forward; oldest first is the mirror.
  if (order === 'newest') return side === 'bottom' ? 'backward' : 'forward';
  return side === 'bottom' ? 'forward' : 'backward';
}

export function isAtRest(state: PartState): boolean {
  return state.kind === 'complete' || state.kind === 'incomplete';
}

const idle = (): Feeder => ({ request: null, key: null, consumed: 0, base: 0, moreAt: null, fromStart: false });

export class ListSession {
  readonly window: RowWindow;
  readonly limit: number;
  private readonly maxBytes: number;
  private readonly feeders: Record<Side, Feeder> = { top: idle(), bottom: idle() };
  /** Rows at the top wait until the bottom has placed its first part, so that the list opens at its anchor. */
  private seeded: boolean;
  /** The row the view opens at: the first row placed below the anchor, or the row kept at the top by a zoom. */
  pivot: string | null = null;
  /**
   * The top's first answer has been placed (or the top has nothing to place). Until then the view cannot
   * be at its pivot for good: rows still to arrive above it move it (seen when the bottom answers first).
   */
  topStarted = true;
  /** A list opened at a row whose record is gone (the issue `anchor_gone`) opens where it was, and says so. */
  anchorGone = false;
  /** Ids added by live mode, shown as new. */
  readonly fresh = new Set<string>();
  /**
   * Ids of rows that follow lines the list skipped: live's high-rate mode put a page newer than the
   * question's window at the head, and the rows below it continue from the window's end. A separator is
   * drawn above each.
   */
  readonly gaps = new Set<string>();
  /** The bottom was asked from the window's end past a head newer than the window: its first row follows a gap. */
  private gapNext = false;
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
    if (opts.keep && opts.keep.rows.length > 0) {
      this.window.add('bottom', opts.keep.rows);
      this.pivot = opts.keep.pivot;
      this.seeded = true;
      return;
    }
    this.seeded = start.kind === 'end';
    if (start.kind === 'end') {
      // The list opens at the end its order starts from: nothing above it but what live mode adds.
      this.window.reachEnd('top');
      this.ask('bottom');
      return;
    }
    this.topStarted = false;
    if (start.kind === 'time') {
      // A time anchor is a place before or after the rows of its instant, the same place for both
      // walks: `inclusive` puts those rows on the backward side. They belong to the bottom.
      const inclusive = this.direction('bottom') === 'backward';
      this.ask('bottom', { ...this.startAnchor(), inclusive }, true);
      this.ask('top', { ...this.startAnchor(), inclusive }, true);
      return;
    }
    this.ask('bottom', { ...this.startAnchor(), inclusive: true }, true);
    this.ask('top', { ...this.startAnchor(), inclusive: false }, true);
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
    if (view.key !== f.key) return 0;
    return f.consumed - f.base;
  }

  /** Whether the view belongs to the side's current question. */
  current(side: Side, view: FeederView): boolean {
    return view.key !== null && view.key === this.feeders[side].key;
  }

  /** Takes the new rows of a feeder into the window. Returns whether anything changed. */
  consume(side: Side, view: FeederView, take: Take): boolean {
    const f = this.feeders[side];
    if (!f.request || view.key !== f.key) return false;
    let changed = false;
    // The plugin says so of the start anchor; a row that exists but no longer matches is not "gone".
    if (f.fromStart && this.start.kind === 'id' && !this.anchorGone && view.issues.some((i) => i.kind === 'anchor_gone')) {
      this.anchorGone = true;
      changed = true;
    }
    if (side === 'top' && !this.topStarted && (view.data !== null || view.state.kind === 'failed' || isAtRest(view.state))) {
      this.topStarted = true;
      changed = true;
    }
    if (!this.seeded) {
      const placed = side === 'bottom' && (view.data !== null || view.state.kind === 'failed' || isAtRest(view.state));
      if (!placed) {
        if (changed) this.changed();
        return changed;
      }
      this.seeded = true;
      changed = true;
    }
    if (view.data && view.data.rows.length > 0) {
      const got = take();
      if (got && got.key === f.key && got.data.rows.length > 0) {
        const acc = got.data;
        const walk: LoadedRow[] = acc.rows.map((row) => ({
          row,
          resource: acc.resources[row.resource] ?? [],
          scope: acc.scopes[row.scope] ?? { name: '', version: '', attributes: [] },
        }));
        f.consumed += walk.length;
        this.place(side, walk);
        changed = true;
      }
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
      const edge = this.window.edge(side);
      if (!edge) return 'none';
      // A row newer than the question's window (a high-rate head of live mode) is no anchor the plugin takes:
      // the bottom continues from the window's end, and the lines between are skipped.
      if (side === 'bottom' && this.order === 'newest' && BigInt(edge.row.t) >= BigInt(this.query.before) * 1_000_000_000n) {
        this.gapNext = true;
        // The window's last nanosecond, inclusive: every row of the window, asked as a new question (the
        // opening one's rows were handed over and forgotten). The plugin refuses an anchor at `before` itself.
        this.ask(side, { time: String(BigInt(this.query.before) * 1_000_000_000n - 1n), inclusive: true });
      } else this.ask(side, { id: edge.row.id });
      this.changed();
      return 'asked';
    }
    if (view.key !== f.key || !isAtRest(view.state) || !view.hasMore || f.moreAt === f.consumed) return 'none';
    f.base = f.consumed;
    f.moreAt = f.consumed;
    return 'more';
  }

  /**
   * Live mode: rows merged at their place by time, by identity, marked new. `rows` are in the order of a
   * forward walk (oldest first); among rows of one instant, a later one in `rows` counts as later. Rows
   * beyond an end the list does not hold (older than everything held, or newer than a head that was let go)
   * are not added. Past the bound the end away from the newest is let go. Returns how many were added.
   */
  add(rows: readonly LoadedRow[]): number {
    const newest = this.order === 'newest';
    const dropSide: Side = newest ? 'bottom' : 'top';
    const r = this.window.merge(rows, newest, dropSide);
    for (const lr of r.placed) if (this.window.has(lr.row.id)) this.fresh.add(lr.row.id);
    if (r.dropped > 0) this.feeders[dropSide] = idle();
    if (r.added > 0) this.changed();
    return r.added;
  }

  /**
   * Live mode at a high rate: the rows held are let go and `rows` (newest first, as a backward page gives
   * them) become the newest end of the list. The bottom then loads from the oldest of them, by id, so nothing
   * is missing below. Rows not held before are marked new, as `add` marks them. Only for a list newest first
   * with at least one row given; returns false otherwise and changes nothing.
   */
  replaceHead(rows: readonly LoadedRow[]): boolean {
    if (this.order !== 'newest' || rows.length === 0) return false;
    const held = this.window;
    const wasHeld = new Set<string>();
    for (const r of rows) if (held.has(r.row.id)) wasHeld.add(r.row.id);
    const now = held.replace(rows);
    const fresh = new Set<string>();
    for (const r of now) if (this.fresh.has(r.row.id) || !wasHeld.has(r.row.id)) fresh.add(r.row.id);
    this.fresh.clear();
    for (const id of fresh) this.fresh.add(id);
    this.gaps.clear();
    this.gapNext = false;
    // The old walks continue from rows no longer held; the bottom is asked again from the new last row.
    this.feeders.top = idle();
    this.feeders.bottom = idle();
    this.seeded = true;
    this.pivot = null;
    this.anchorGone = false;
    this.changed();
    return true;
  }

  private place(side: Side, walk: LoadedRow[]): void {
    const r = this.window.add(side, walk);
    if (side === 'bottom' && this.gapNext && r.added > 0) {
      const first = walk.find((lr) => this.window.has(lr.row.id));
      if (first) this.gaps.add(first.row.id);
      this.gapNext = false;
    }
    if (this.pivot === null && side === 'bottom' && this.start.kind !== 'end' && r.added > 0)
      this.pivot = walk.find((lr) => this.window.has(lr.row.id))!.row.id;
    // The far end's feeder starts afresh from the row then at that end, when the view returns there.
    if (r.dropped > 0) this.feeders[otherSide(side)] = idle();
  }

  private startAnchor(): Anchor {
    return this.start.kind === 'time' ? { time: this.start.ns } : { id: this.start.kind === 'id' ? this.start.id : '' };
  }

  private ask(side: Side, anchor?: Anchor, fromStart = false): void {
    const request: RowsRequest = {
      op: 'rows',
      query: this.query,
      limit: this.limit,
      direction: this.direction(side),
      max_bytes: this.maxBytes,
    };
    if (anchor) request.anchor = anchor;
    this.feeders[side] = { ...idle(), request, key: questionKey('rows', request), fromStart };
  }
}
