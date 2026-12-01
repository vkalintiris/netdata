// The chart's width and its grid. The plot follows the width at once; the grid follows it after a pause,
// and only by real steps (`chooseGrid`), so that a resize does not re-ask the timeline on every pixel.

import { useCallback, useEffect, useRef, useState } from 'react';
import type { Window } from '../../api/wire';
import type { Zone } from '../../lib/time';
import { chooseGrid, targetBuckets, type ChartGrid } from './grid';

const SETTLE_MS = 250;

/** `[ref, width now, width after a pause]`; both 0 until measured. */
export function useWidth(): [(el: HTMLElement | null) => void, number, number] {
  const [raw, setRaw] = useState(0);
  const [settled, setSettled] = useState(0);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const observer = useRef<ResizeObserver | null>(null);

  const ref = useCallback((el: HTMLElement | null) => {
    observer.current?.disconnect();
    observer.current = null;
    if (!el) return;
    const first = Math.floor(el.getBoundingClientRect().width);
    setRaw(first);
    setSettled(first);
    if (typeof ResizeObserver === 'undefined') return;
    observer.current = new ResizeObserver((entries) => {
      const w = Math.floor(entries[0]?.contentRect.width ?? 0);
      setRaw(w);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => setSettled(w), SETTLE_MS);
    });
    observer.current.observe(el);
  }, []);

  useEffect(
    () => () => {
      observer.current?.disconnect();
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  return [ref, raw, settled];
}

/** The grid for the window, zone and width; the same object while it does not change by a real step. */
export function useGrid(w: Window, zone: Zone, width: number): ChartGrid | null {
  const [grid, setGrid] = useState<ChartGrid | null>(null);
  const next = width > 0 ? chooseGrid(w, zone, targetBuckets(width), grid) : null;
  // Kept in state so the next choice can keep it (React's pattern for values derived from earlier renders).
  if (next !== grid) setGrid(next);
  return next;
}
