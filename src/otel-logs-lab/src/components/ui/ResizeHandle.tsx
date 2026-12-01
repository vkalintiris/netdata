// A vertical handle that resizes a panel: drag it, or focus it and use the arrow keys (Shift for larger
// steps), Home and End. It is a `separator` with its value, as ARIA describes.

import { useEffect, useRef, type KeyboardEvent, type PointerEvent } from 'react';

export function ResizeHandle({
  label,
  width,
  min,
  max,
  onWidth,
  side,
}: {
  label: string;
  width: number;
  min: number;
  max: number;
  onWidth: (w: number) => void;
  /** Where the panel is: dragging toward it narrows it. */
  side: 'left' | 'right';
}) {
  const drag = useRef<{ x: number; w: number } | null>(null);
  // Key repeats may arrive before the new width renders: they step from the last width set.
  const latest = useRef(width);
  useEffect(() => {
    latest.current = width;
  }, [width]);
  const clamp = (w: number) => Math.round(Math.min(max, Math.max(min, w)));
  const set = (w: number) => {
    latest.current = clamp(w);
    onWidth(latest.current);
  };
  const sign = side === 'left' ? 1 : -1;
  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    drag.current = { x: e.clientX, w: width };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (drag.current) set(drag.current.w + sign * (e.clientX - drag.current.x));
  };
  const onPointerUp = () => {
    drag.current = null;
  };
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 64 : 16;
    const keys: Record<string, number> = { ArrowLeft: -sign * step, ArrowRight: sign * step };
    if (e.key in keys) set(latest.current + keys[e.key]!);
    else if (e.key === 'Home') set(min);
    else if (e.key === 'End') set(max);
    else return;
    e.preventDefault();
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={width}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      className="w-1 shrink-0 cursor-col-resize touch-none bg-line/0 outline-none hover:bg-accent/40 focus-visible:bg-accent"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      onKeyDown={onKeyDown}
    />
  );
}
