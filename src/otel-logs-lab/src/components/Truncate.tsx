// A label that keeps to its area: cut with an ellipsis when the area is too narrow, the whole text in a
// tooltip (and for screen readers) only then. Field names are cut at the front (`from="start"`): the last
// segments of a path tell fields apart.

import { useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { Tooltip } from './ui/Tooltip';

/** Whether the element's text is cut (wider than its box); follows the box's size and the text. */
export function useIsCut(ref: RefObject<HTMLElement | null>, text: string): boolean {
  const [cut, setCut] = useState(false);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const check = () => setCut(el.scrollWidth > el.clientWidth);
    check();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(check);
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref, text]);
  return cut;
}

/**
 * The longest tail of `text` that fits, after an ellipsis: whole segments (after a `.` or `/`) when the
 * last one fits, so "a.b.content.items[].text" becomes "…content.items[].text"; else the last segment
 * itself cut at its front. `text` itself when it fits.
 */
export function cutFront(text: string, fits: (shown: string) => boolean): string {
  if (fits(text)) return text;
  let last = 0;
  for (let i = 1; i < text.length; i++) {
    const c = text[i - 1];
    if (c !== '.' && c !== '/') continue;
    last = i;
    const shown = `…${text.slice(i)}`;
    if (fits(shown)) return shown;
  }
  // Not even the last segment fits: the fewest characters cut from its front.
  let lo = last + 1;
  let hi = text.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (fits(`…${text.slice(mid)}`)) hi = mid;
    else lo = mid + 1;
  }
  return `…${text.slice(Math.min(lo, text.length - 1))}`;
}

let canvas: HTMLCanvasElement | null = null;

/** The width of `s` in the element's font, in CSS pixels. Replaced in tests, where nothing is laid out. */
export const textWidth = {
  measure(el: HTMLElement, s: string): number {
    canvas ??= document.createElement('canvas');
    const ctx = canvas.getContext('2d');
    if (!ctx) return 0;
    ctx.font = getComputedStyle(el).font;
    return ctx.measureText(s).width;
  },
};

/**
 * The text shown in `el`'s width with its front cut, and the width of the whole text: the box keeps that
 * width (shrinking where there is less room), so the room measured is not the width of the cut text. The
 * whole text while nothing is laid out.
 */
function useFrontCut(ref: RefObject<HTMLElement | null>, text: string, on: boolean): { shown: string; width: number | null } {
  const [state, setState] = useState<{ text: string; shown: string; width: number | null }>({ text, shown: text, width: null });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!on || !el) return;
    const check = () => {
      const room = el.clientWidth;
      // No layout (hidden, or a test): the whole text, clipped by the box.
      if (room === 0) return setState((s) => (s.text === text && s.shown === text && s.width === null ? s : { text, shown: text, width: null }));
      const width = Math.ceil(textWidth.measure(el, text));
      const shown = cutFront(text, (t) => textWidth.measure(el, t) <= room + 0.5);
      setState((s) => (s.text === text && s.shown === shown && s.width === width ? s : { text, shown, width }));
    };
    check();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(check);
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref, text, on]);
  if (!on || state.text !== text) return { shown: text, width: null };
  return { shown: state.shown, width: state.width };
}

/**
 * `inControl`: the label is inside a control (a button, an option) that is the Tab stop and carries the
 * name, so a cut label adds no Tab stop and no `aria-label` of its own; only the whole text on hover.
 * `from="start"`: cut at the front, keeping the tail (field names); `children` are then not used.
 * `tip={false}`: no tooltip of its own, where the control around it already shows the whole name.
 */
export function Truncate({
  text,
  children,
  className = '',
  inControl = false,
  from = 'end',
  tip = true,
}: {
  text: string;
  children?: ReactNode;
  className?: string;
  inControl?: boolean;
  from?: 'end' | 'start';
  tip?: boolean;
}) {
  const ref = useRef<HTMLSpanElement>(null);
  const front = from === 'start';
  const endCut = useIsCut(ref, text);
  const { shown, width } = useFrontCut(ref, text, front);
  const cut = front ? shown !== text : endCut;
  const own = cut && !inControl ? { 'aria-label': text, tabIndex: 0 } : {};
  const span = front ? (
    <span
      ref={ref}
      className={`block min-w-0 max-w-full overflow-hidden whitespace-nowrap ${className}`}
      style={width === null ? undefined : { width }}
      data-cut={cut ? 'true' : undefined}
      data-truncate="start"
      {...own}
    >
      <span aria-hidden={cut || undefined}>{shown}</span>
      {cut ? <span className="sr-only">{text}</span> : null}
    </span>
  ) : (
    <span ref={ref} className={`block min-w-0 truncate ${className}`} data-cut={cut ? 'true' : undefined} {...own}>
      {children ?? text}
    </span>
  );
  return cut && tip ? <Tooltip content={text}>{span}</Tooltip> : span;
}
