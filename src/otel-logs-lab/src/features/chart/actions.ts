// The chart's writes to parameters other features own. `state/actions.ts` has no named action for them yet;
// these are local adapters until it does (`setRange(after, before)` for the time feature's `range`,
// `openListAt(anchor)` for the list's `anchor`).

import type { Seconds, Window } from '../../api/wire';
import { addressStore } from '../../state/store';
import type { Edge } from './grid';

/**
 * The range a drag selects, in whole seconds within the window; `null` for a selection shorter than a
 * second, which is not a zoom.
 */
export function zoomRange(a: number, b: number, w: Window): Window | null {
  const lo = Math.max(w.after, Math.floor(Math.min(a, b)));
  const hi = Math.min(w.before, Math.ceil(Math.max(a, b)));
  if (hi - lo < 1) return null;
  if (lo === w.after && hi === w.before) return null;
  return { after: lo, before: hi };
}

/** A bar opens the list at its newest instant, or at its oldest when the list is oldest first. */
export function anchorFor(bar: Edge, order: 'newest' | 'oldest'): string {
  const ns = order === 'oldest' ? BigInt(bar.start) * 1_000_000_000n : BigInt(bar.end) * 1_000_000_000n - 1n;
  return `t:${ns}`;
}

/** Zoom: an absolute range, a step of the browser's history, so "back" returns. */
export function setRange(after: Seconds, before: Seconds): void {
  addressStore().set('time', { range: { kind: 'absolute', after, before } });
}

export function openListAt(anchor: string): void {
  addressStore().set('list', { anchor });
}
