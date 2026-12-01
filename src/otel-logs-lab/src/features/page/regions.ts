// Moving the focus between the page's regions, and the frame's controls that a key press works. The frame
// marks each region with `data-slot`; it gives them no focus target, no switch for the fields drawer and no
// action for the view, so these read the frame's DOM (reported as a gap: the frame should own them).

export type Region = 'bar' | 'query' | 'chart' | 'fields' | 'list' | 'record';

export const REGION_WORDS: Record<Region, string> = {
  bar: 'the bar',
  query: 'the query bar',
  chart: 'the chart',
  fields: 'the fields',
  list: 'the list',
  record: 'the record',
};

/** Elements a region prefers to receive the focus: its own keyboard surface before its first control. */
const PREFERRED = '[data-region-focus], [role="listbox"], [aria-label="Record"][tabindex]';
const TABBABLE =
  'button:not([disabled]), [href], input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

function regionElement(region: Region, doc: Document): HTMLElement | null {
  // The page's own controls sit in the bar too; the bar's first control is the time feature's.
  return doc.querySelector<HTMLElement>(`[data-slot="${region}"]`);
}

/** Focuses `region`; false when it is not on the page (a closed record, the services view). */
export function focusRegion(region: Region, doc: Document = document): boolean {
  const el = regionElement(region, doc);
  if (!el) return false;
  const target = el.querySelector<HTMLElement>(PREFERRED) ?? el.querySelector<HTMLElement>(TABBABLE);
  if (!target) return false;
  target.focus();
  return doc.activeElement === target;
}

/** The free-text box of the query bar. */
export function focusFreeText(doc: Document = document): boolean {
  const el = doc.querySelector<HTMLInputElement>('[data-slot="query"] [data-testid="query-text"], [data-slot="query"] input[aria-label="Free text"]');
  if (!el) return false;
  el.focus();
  el.select();
  return true;
}

/** The frame's "Fields" button, shown on narrow windows only. */
function drawerTrigger(doc: Document): HTMLButtonElement | null {
  for (const b of doc.querySelectorAll<HTMLButtonElement>('header button[aria-haspopup="dialog"]')) if (b.textContent?.trim() === 'Fields') return b;
  return null;
}

/** Opens or closes the fields drawer; false when there is none (a wide window). */
export function toggleFieldsDrawer(doc: Document = document): boolean {
  const t = drawerTrigger(doc);
  if (!t) return false;
  t.click();
  return true;
}

/** The frame's Logs | Services switch: presses the button that is not pressed. Returns the new view's name. */
export function toggleView(doc: Document = document): string | null {
  const other = doc.querySelector<HTMLButtonElement>('[role="group"][aria-label="View"] button[aria-pressed="false"]');
  if (!other) return null;
  other.click();
  return other.textContent?.trim() ?? null;
}
