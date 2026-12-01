// A label that keeps to its area: cut with an ellipsis when the area is too narrow, the whole text in a
// tooltip (and for screen readers) only then.

import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Tooltip } from './ui/Tooltip';

export function Truncate({ text, children, className = '' }: { text: string; children?: ReactNode; className?: string }) {
  const ref = useRef<HTMLSpanElement>(null);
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
  }, [text]);
  const span = (
    <span ref={ref} className={`block min-w-0 truncate ${className}`} {...(cut ? { 'aria-label': text, tabIndex: 0 } : {})}>
      {children ?? text}
    </span>
  );
  return cut ? <Tooltip content={text}>{span}</Tooltip> : span;
}
