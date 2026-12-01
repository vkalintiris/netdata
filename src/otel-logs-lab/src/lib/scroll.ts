// Scrolling a row or a line into view inside its region only. The page never scrolls as a whole (the
// frame clips `html`, `body` and itself), and this moves only the nearest scrolling ancestor.

/** The nearest ancestor that scrolls vertically, or `null`. */
export function scrollParent(el: Element): HTMLElement | null {
  for (let p = el.parentElement; p; p = p.parentElement) {
    const o = getComputedStyle(p).overflowY;
    if ((o === 'auto' || o === 'scroll') && p.scrollHeight > p.clientHeight) return p;
  }
  return null;
}

/**
 * Brings `el` into view within its scrolling ancestor: `nearest` moves as little as possible, `center`
 * centres it. Never scrolls anything else (unlike `Element.scrollIntoView`).
 */
export function scrollIntoRegion(el: Element, block: 'nearest' | 'center' = 'nearest'): void {
  const box = scrollParent(el);
  if (!box) return;
  const b = box.getBoundingClientRect();
  const r = el.getBoundingClientRect();
  const top = r.top - b.top + box.scrollTop;
  if (block === 'center') box.scrollTop = top - (box.clientHeight - r.height) / 2;
  else if (r.top < b.top) box.scrollTop = top;
  else if (r.bottom > b.bottom) box.scrollTop = top - box.clientHeight + r.height;
}
