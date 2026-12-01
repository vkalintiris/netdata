// The page's key handler: one listener on the document, after every region's own handler (a key a region
// used is marked handled and left alone), never while the user types.

import { useEffect, useEffectEvent } from 'react';
import { announce } from './announce';
import { focusFreeText, focusRegion, REGION_WORDS, toggleFieldsDrawer, toggleView, type Region } from './regions';
import { pageShortcutOf, type PageAction } from './shortcuts';

export interface PageHandlers {
  help(): void;
  saved(): void;
  link(): void;
}

/** Does one page action; returns false when it could do nothing (and says so). */
export function runAction(action: PageAction, h: PageHandlers, doc: Document = document): boolean {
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
      if (focusFreeText(doc)) return true;
      announce('The free-text box is not on the page.');
      return false;
    case 'view': {
      const now = toggleView(doc);
      if (now) announce(`Showing ${now.toLowerCase()}.`);
      return now !== null;
    }
    case 'region:fields':
      // On a narrow window the fields are a drawer: the key opens or closes it.
      if (toggleFieldsDrawer(doc)) return true;
      return region('fields', doc);
    default:
      return region(action.slice('region:'.length) as Region, doc);
  }
}

function region(r: Region, doc: Document): boolean {
  if (focusRegion(r, doc)) return true;
  announce(r === 'record' ? 'No record is open.' : `${REGION_WORDS[r][0]!.toUpperCase()}${REGION_WORDS[r].slice(1)} is not on the page.`);
  return false;
}

/** Inside a panel or dialog only these act: closing the sheet, and closing the fields drawer. */
const IN_DIALOG: readonly PageAction[] = ['help', 'region:fields'];

export function useKeyboard(h: PageHandlers): void {
  const onKey = useEffectEvent((e: KeyboardEvent) => {
    const s = pageShortcutOf(e);
    if (!s) return;
    const inDialog = (e.target as Element | null)?.closest?.('[role="dialog"]') ?? null;
    if (inDialog && !IN_DIALOG.includes(s.action)) return;
    e.preventDefault();
    runAction(s.action, h);
  });
  useEffect(() => {
    const l = (e: KeyboardEvent) => onKey(e);
    document.addEventListener('keydown', l);
    return () => document.removeEventListener('keydown', l);
  }, []);
}
