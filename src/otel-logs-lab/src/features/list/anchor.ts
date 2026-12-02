// The list's `anchor` address parameter (design 3.7): a row id, or `t:<nanoseconds>` for an instant.

import { isNanosText, type Anchor } from '../../api/wire';

/** Where a list opens: the end of the range where the order starts, an instant, or a row. */
export type Start = { kind: 'end' } | { kind: 'time'; ns: string } | { kind: 'id'; id: string };

export const END: Start = { kind: 'end' };

/** `null` when the text is not an anchor (the page then opens at the end and says so). */
export function parseAnchor(text: string | null): Start | null {
  if (text === null || text === '') return END;
  if (text.startsWith('t:')) {
    const ns = text.slice(2);
    return isNanosText(ns) && !ns.startsWith('-') ? { kind: 'time', ns } : null;
  }
  return { kind: 'id', id: text };
}

export function formatAnchor(start: Start): string | null {
  switch (start.kind) {
    case 'end':
      return null;
    case 'time':
      return `t:${start.ns}`;
    case 'id':
      return start.id;
  }
}

export function wireAnchor(start: Start): Anchor | undefined {
  switch (start.kind) {
    case 'end':
      return undefined;
    case 'time':
      return { time: start.ns };
    case 'id':
      return { id: start.id };
  }
}

/**
 * Where the marker of an asked time goes among rows in page order: above the first row of the side the list
 * opened on (at or before the instant when newest first, at or after it when oldest first: the rows of the
 * instant itself are below it, as the session splits them), or `times.length` after them all.
 */
export function markerIndex(ns: bigint, times: readonly bigint[], order: 'newest' | 'oldest'): number {
  for (let i = 0; i < times.length; i++) {
    const t = times[i]!;
    if (order === 'newest' ? t <= ns : t >= ns) return i;
  }
  return times.length;
}

/** The fewest digits that show an instant exactly: seconds, milliseconds or nanoseconds. */
export function precisionOf(ns: bigint): 's' | 'ms' | 'ns' {
  if (ns % 1_000_000_000n === 0n) return 's';
  return ns % 1_000_000n === 0n ? 'ms' : 'ns';
}
