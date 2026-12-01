// A text of megabytes in a box of its own: only the lines in view are laid out. Lines longer than `WIDTH`
// characters continue on the next row, so every row has the same height and a single-line value of
// megabytes (minified JSON) scrolls as easily as a stack trace.

import { useLayoutEffect, useMemo, useRef } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { scrollIntoRegion } from '../../lib/scroll';
import { segmentsOf } from './search';

/** Characters per row at most. */
export const WIDTH = 200;
const ROW_PX = 16;

/** The start of every row: at each line and every `WIDTH` characters within a long line. */
export function rowStarts(text: string, width = WIDTH): number[] {
  const out: number[] = [];
  let start = 0;
  for (;;) {
    out.push(start);
    const nl = text.indexOf('\n', start);
    const end = nl < 0 ? text.length : nl;
    if (end - start > width) {
      start += width;
      continue;
    }
    if (nl < 0) break;
    start = nl + 1;
  }
  return out;
}

/** The row that holds `offset`. */
export function rowOf(starts: readonly number[], offset: number): number {
  let lo = 0;
  let hi = starts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (starts[mid]! <= offset) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

export function BigText({ text, marks, termLen, current, label }: { text: string; marks?: readonly number[]; termLen: number; current: number | null; label: string }) {
  const starts = useMemo(() => rowStarts(text), [text]);
  const box = useRef<HTMLDivElement>(null);
  // eslint-disable-next-line react-hooks/incompatible-library
  const v = useVirtualizer({ count: starts.length, getScrollElement: () => box.current, estimateSize: () => ROW_PX, overscan: 20 });

  // The current match: its row to the middle of the box, and the box into the panel's view.
  useLayoutEffect(() => {
    if (current === null || current < 0 || !box.current) return;
    const row = rowOf(starts, current);
    box.current.scrollTop = Math.max(0, row * ROW_PX - (box.current.clientHeight - ROW_PX) / 2);
    scrollIntoRegion(box.current, 'nearest');
  }, [current, starts]);

  const rowEnd = (i: number) => {
    const next = starts[i + 1];
    if (next === undefined) return text.length;
    // A row that ends at a line break leaves the break out.
    return text.charCodeAt(next - 1) === 10 ? next - 1 : next;
  };

  return (
    <div
      ref={box}
      className="max-h-96 overflow-auto rounded border border-line bg-bg font-mono text-xs leading-4"
      style={{ height: Math.min(starts.length * ROW_PX + 2, 384) }}
      tabIndex={0}
      role="region"
      aria-label={label}
      data-testid="big-text"
    >
      <div style={{ height: v.getTotalSize(), position: 'relative', minWidth: 'max-content' }}>
        {v.getVirtualItems().map((it) => (
          <div key={it.index} className="absolute left-0 whitespace-pre px-1" style={{ top: it.start, height: ROW_PX }}>
            {segmentsOf(text, starts[it.index]!, rowEnd(it.index), marks, termLen, current).map((s, i) =>
              s.mark === 'none' ? (
                <span key={i}>{s.text}</span>
              ) : (
                <mark key={i} data-current={s.mark === 'current' || undefined} className={s.mark === 'current' ? 'bg-orange-400 text-black' : 'bg-amber-200 text-inherit dark:bg-amber-700/60'}>
                  {s.text}
                </mark>
              ),
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
