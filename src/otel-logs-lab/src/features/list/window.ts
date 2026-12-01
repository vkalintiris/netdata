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

  reachEnd(side: Side): void {
    this.ends[side] = true;
    this.trimmed[side] = false;
  }
}
