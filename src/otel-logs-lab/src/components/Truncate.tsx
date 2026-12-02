// A label that keeps to its area: cut with an ellipsis when the area is too narrow, the whole text in a
// tooltip (and for screen readers) only then.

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
 * `inControl`: the label is inside a control (a button, an option) that is the Tab stop and carries the
 * name, so a cut label adds no Tab stop and no `aria-label` of its own; only the whole text on hover.
 */
export function Truncate({ text, children, className = '', inControl = false }: { text: string; children?: ReactNode; className?: string; inControl?: boolean }) {
  const ref = useRef<HTMLSpanElement>(null);
  const cut = useIsCut(ref, text);
  const own = cut && !inControl ? { 'aria-label': text, tabIndex: 0 } : {};
  const span = (
    <span ref={ref} className={`block min-w-0 truncate ${className}`} data-cut={cut ? 'true' : undefined} {...own}>
      {children ?? text}
    </span>
  );
  return cut ? <Tooltip content={text}>{span}</Tooltip> : span;
}
