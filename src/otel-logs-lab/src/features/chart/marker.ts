// The instant the chart marks (design 3.3): the row hovered in the list, else the row the record panel
// shows. The rows store (`state/rows.ts`) has no hovered row yet; `setHoveredRow` is a local adapter the
// list can call until the store carries it.

import { useSyncExternalStore } from 'react';
import { isNanosText, nanosToMillis } from '../../api/wire';
import { rowsStore, useLoadedRows, type LoadedRows } from '../../state/rows';

let hovered: string | null = null;
const listeners = new Set<() => void>();

/** The `t` (nanoseconds as text) of the hovered row, or `null` when none is. */
export function setHoveredRow(t: string | null): void {
  if (t === hovered) return;
  hovered = t;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const get = () => hovered;

/** The instant of the open record among the loaded rows, as nanoseconds text. */
export function currentInstant(s: LoadedRows): string | null {
  if (s.current === null) return null;
  const i = rowsStore().indexOf(s.current);
  return i === null ? null : (s.rows[i]?.row.t ?? null);
}

/** The instant to mark, in seconds (fractional), or `null`. */
export function useMarkedInstant(): number | null {
  const h = useSyncExternalStore(subscribe, get, get);
  const current = currentInstant(useLoadedRows());
  const t = h ?? current;
  if (t === null || !isNanosText(t)) return null;
  return nanosToMillis(BigInt(t)) / 1000;
}
