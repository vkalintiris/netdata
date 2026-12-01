// The rows the list holds, in page order (design 3.5): rows are added at either end by identity, at most
// `max` are held, and adding at one end lets go of the other end, the one far from the view.

import type { LoadedRow } from '../../state/rows';

export type Side = 'top' | 'bottom';

export const MAX_ROWS = 5000;

export const otherSide = (s: Side): Side => (s === 'top' ? 'bottom' : 'top');

export interface AddResult {
  added: number;
  /** Rows let go at the other end. */
  dropped: number;
}

export class RowWindow {
  /** Page order, top first. A new array on every change, so that readers can compare by reference. */
  rows: readonly LoadedRow[] = [];
  /** The range's end is reached on that side: nothing more to load there. */
  readonly ends: Record<Side, boolean> = { top: false, bottom: false };
  /** Rows were let go on that side; they load again by anchor when the view returns. */
  readonly trimmed: Record<Side, boolean> = { top: false, bottom: false };
  private ids = new Set<string>();
  private index: Map<string, number> | null = null;

  constructor(readonly max: number = MAX_ROWS) {}

  get size(): number {
    return this.rows.length;
  }

  has(id: string): boolean {
    return this.ids.has(id);
  }

  indexOf(id: string): number | null {
    this.index ??= new Map(this.rows.map((r, i) => [r.row.id, i]));
    return this.index.get(id) ?? null;
  }

  edge(side: Side): LoadedRow | undefined {
    return side === 'top' ? this.rows[0] : this.rows[this.rows.length - 1];
  }

  /**
   * Adds rows at one end. `walk` is in the order of the walk away from the list: for the top, the first row
   * goes just above the current top. Rows already held are skipped (live mode and inclusive anchors send
   * some twice).
   */
  add(side: Side, walk: readonly LoadedRow[]): AddResult {
    const fresh: LoadedRow[] = [];
    for (const r of walk) {
      if (this.ids.has(r.row.id)) continue;
      this.ids.add(r.row.id);
      fresh.push(r);
    }
    if (fresh.length === 0) return { added: 0, dropped: 0 };
    let rows = side === 'bottom' ? [...this.rows, ...fresh] : [...fresh.reverse(), ...this.rows];
    let dropped = 0;
    if (rows.length > this.max) {
      dropped = rows.length - this.max;
      const gone = side === 'bottom' ? rows.slice(0, dropped) : rows.slice(this.max);
      rows = side === 'bottom' ? rows.slice(dropped) : rows.slice(0, this.max);
      for (const r of gone) this.ids.delete(r.row.id);
      const far = otherSide(side);
      this.trimmed[far] = true;
      this.ends[far] = false;
    }
    this.rows = rows;
    this.index = null;
    return { added: fresh.length, dropped };
  }

  /**
   * Merges rows at their place by time (live mode; late records included). `descending` is the page order:
   * newest first. Among rows of one instant, a row that came later from the plugin counts as later. A row
   * that would fall beyond an end not reached is outside what the list holds and is not added; rows already
   * held are dropped. Past the bound, rows are let go at `dropSide`. Returns the rows added.
   */
  merge(rows: readonly LoadedRow[], descending: boolean, dropSide: Side): AddResult & { placed: LoadedRow[] } {
    const t = (lr: LoadedRow) => BigInt(lr.row.t);
    // Ascending by time, keeping the plugin's order among equal times.
    const incoming = rows
      .filter((lr, i) => !this.ids.has(lr.row.id) && rows.findIndex((x) => x.row.id === lr.row.id) === i)
      .map((lr, i) => ({ lr, i, t: t(lr) }))
      .sort((a, b) => (a.t < b.t ? -1 : a.t > b.t ? 1 : a.i - b.i));
    if (incoming.length === 0) return { added: 0, dropped: 0, placed: [] };
    const held = descending ? [...this.rows].reverse() : [...this.rows];
    const heldT = held.map(t);
    // `ends` are in page order: in ascending order the older end is the top when oldest first.
    const olderEnd: Side = descending ? 'bottom' : 'top';
    const newerEnd: Side = descending ? 'top' : 'bottom';
    const out: LoadedRow[] = [];
    const placed: LoadedRow[] = [];
    let j = 0;
    for (const { lr, t: rt } of incoming) {
      // A new row goes after every held row of the same instant: it came later.
      while (j < held.length && heldT[j]! <= rt) out.push(held[j++]!);
      const beyondOlder = j === 0 && held.length > 0 && !this.ends[olderEnd];
      const beyondNewer = j === held.length && held.length > 0 && !this.ends[newerEnd];
      if (beyondOlder || beyondNewer) continue;
      out.push(lr);
      placed.push(lr);
      this.ids.add(lr.row.id);
    }
    while (j < held.length) out.push(held[j++]!);
    if (placed.length === 0) return { added: 0, dropped: 0, placed };
    let next = descending ? out.reverse() : out;
    let dropped = 0;
    if (next.length > this.max) {
      dropped = next.length - this.max;
      const gone = dropSide === 'bottom' ? next.slice(this.max) : next.slice(0, dropped);
      next = dropSide === 'bottom' ? next.slice(0, this.max) : next.slice(dropped);
      for (const r of gone) this.ids.delete(r.row.id);
      this.trimmed[dropSide] = true;
      this.ends[dropSide] = false;
    }
    this.rows = next;
    this.index = null;
    return { added: placed.length, dropped, placed };
  }

  /**
   * Lets go of every row held and holds `rows` (page order) as the newest end: the top is the end of the
   * range, the bottom is open and loads from the last of them. Repeats are dropped; past the bound the rows
   * at the bottom are not taken. Returns the rows now held.
   */
  replace(rows: readonly LoadedRow[]): readonly LoadedRow[] {
    const ids = new Set<string>();
    const next: LoadedRow[] = [];
    for (const r of rows) {
      if (next.length === this.max) break;
      if (ids.has(r.row.id)) continue;
      ids.add(r.row.id);
      next.push(r);
    }
    this.rows = next;
    this.ids = ids;
    this.index = null;
    this.ends.top = true;
    this.trimmed.top = false;
    this.ends.bottom = false;
    this.trimmed.bottom = false;
    return next;
  }

  reachEnd(side: Side): void {
    this.ends[side] = true;
    this.trimmed[side] = false;
  }
}
