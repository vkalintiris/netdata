// The instant the chart marks (design 3.3): the row hovered in the list, else the row the record panel
// shows; both from the rows store.

import { isNanosText, nanosToMillis, type NanosText } from '../../api/wire';
import { rowsStore, useHovered, useLoadedRows, type LoadedRows } from '../../state/rows';

/** The instant of the open record among the loaded rows, as nanoseconds text. */
export function currentInstant(s: LoadedRows): string | null {
  if (s.current === null) return null;
  const i = rowsStore().indexOf(s.current);
  return i === null ? null : (s.rows[i]?.row.t ?? null);
}

/** Nanoseconds text to seconds (fractional); `null` for anything else. */
export function secondsOfNanos(t: NanosText | null): number | null {
  if (t === null || !isNanosText(t)) return null;
  return nanosToMillis(BigInt(t)) / 1000;
}

/** The instant to mark, in seconds (fractional), or `null`. */
export function useMarkedInstant(): number | null {
  const hovered = useHovered();
  const current = currentInstant(useLoadedRows());
  return secondsOfNanos(hovered?.t ?? current);
}
