// The page's key handler: one listener on the document, after every region's own handler (a key a region
// used is marked handled and left alone), never while the user types.

import { useEffect, useEffectEvent } from 'react';
import { showView } from '../../state/actions';
import { announce } from '../../state/announce';
import { focusRegion, toggleFieldsDrawer, useFieldsDrawer, useNarrow, type Region } from '../../state/frame';
import { addressStore } from '../../state/store';
import { pageShortcutOf, type PageAction } from './shortcuts';

export interface PageHandlers {
  help(): void;
  saved(): void;
  link(): void;
}

const REGION_WORDS: Partial<Record<Region, string>> = {
  bar: 'The bar',
  query: 'The query bar',
  chart: 'The chart',
  fields: 'The fields panel',
  list: 'The list',
  record: 'The record',
};

/** Inside a region, the element its keys work on: the list's rows, the record panel. */
const SURFACE = '[role="listbox"], [aria-label="Record"][tabindex]';

/** Moves the focus to a region, and on to its keyboard surface when it has one. */
export function goToRegion(r: Region, doc: Document = document): boolean {
  if (!focusRegion(r)) {
    announce(r === 'record' ? 'No record is open.' : `${REGION_WORDS[r] ?? r} is not on the page.`);
    return false;
  }
  doc.querySelector<HTMLElement>(`[data-region="${r}"]`)?.querySelector<HTMLElement>(SURFACE)?.focus();
  return true;
}

/** Escape in a query box with nothing left to close or undo: the focus goes to the list (the services when shown). */
export function leaveBoxForList(): boolean {
  return goToRegion(addressStore().get().address.main === 'services' ? 'services' : 'list');
}

export function focusFreeText(doc: Document = document): boolean {
  const el = doc.querySelector<HTMLInputElement>('[data-region="query"] [data-testid="query-text"]');
  if (!el) {
    announce('The search box is not on the page.');
    return false;
  }
  el.focus();
  el.select();
  return true;
}

/** `q`: the cursor in the query bar's condition box, as `/` puts it in the free-text box (typing after `q` fired shortcuts). */
export function focusConditionBox(doc: Document = document): boolean {
  const el = doc.querySelector<HTMLInputElement>('[data-region="query"] input[aria-label="Add a condition"]');
  if (!el) return goToRegion('query', doc);
  el.focus();
  return true;
}

/** Does one page action; `narrow` says whether the fields are a drawer. */
export function runAction(action: PageAction, h: PageHandlers, narrow: boolean): boolean {
  switch (action) {
    case 'help':
      h.help();
      return true;
    case 'saved':
      h.saved();
      return true;
    case 'link':
      h.link();
      return true;
    case 'text':
      return focusFreeText();
    case 'condition':
      return focusConditionBox();
    case 'view': {
      const next = addressStore().get().address.main === 'logs' ? 'services' : 'logs';
      showView(next);
      announce(next === 'logs' ? 'Showing the logs.' : 'Showing the services.');
      // The switch may take away the region that had the focus, which then falls to the document: once the
      // view is drawn, the focus goes to the one now shown.
      setTimeout(() => {
        const active = document.activeElement;
        if (active && active !== document.body && active.isConnected) return;
        goToRegion(next === 'logs' ? 'list' : 'services');
      }, 0);
      return true;
    }
    case 'region:fields':
      if (narrow) {
        toggleFieldsDrawer();
        return true;
      }
      return goToRegion('fields');
    default:
      return goToRegion(action.slice('region:'.length) as Region);
  }
}

/** Inside a panel or dialog only these act: closing the sheet, and closing the fields drawer. */
const IN_DIALOG: readonly PageAction[] = ['help', 'region:fields'];

export function useKeyboard(h: PageHandlers): void {
  const narrow = useNarrow();
  const [drawerOpen] = useFieldsDrawer();
  const onKey = useEffectEvent((e: KeyboardEvent) => {
    const s = pageShortcutOf(e);
    if (!s) return;
    const inDialog = (e.target as Element | null)?.closest?.('[role="dialog"]') ?? null;
    if (inDialog && !IN_DIALOG.includes(s.action)) return;
    if (inDialog && s.action === 'region:fields' && !(narrow && drawerOpen)) return;
    e.preventDefault();
    runAction(s.action, h, narrow);
  });
  useEffect(() => {
    const l = (e: KeyboardEvent) => onKey(e);
    document.addEventListener('keydown', l);
    return () => document.removeEventListener('keydown', l);
  }, []);
}
