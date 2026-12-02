// The page's shortcuts (design 3.10): the keys the page itself handles, registered in `state/keys.ts` like
// every feature's: its single keys, its saved searches, and the keys of the shared menus and dialogs, which
// the page describes for them. Page keys are single characters without modifiers and never act while the
// user types.

import type { Scope, Shortcut } from '../../state/keys';

export type PageAction =
  | 'help'
  | 'text'
  | 'region:bar'
  | 'region:query'
  | 'region:chart'
  | 'region:fields'
  | 'region:list'
  | 'region:record'
  | 'view'
  | 'saved'
  | 'link';

export interface PageShortcut extends Shortcut {
  scope: 'page';
  action: PageAction;
}

export const PAGE_SHORTCUTS: readonly PageShortcut[] = [
  { keys: ['?'], label: 'Show the shortcuts', scope: 'page', action: 'help' },
  { keys: ['/'], label: 'Search the text (the free-text box)', scope: 'page', action: 'text' },
  { keys: ['b'], label: 'Go to the bar of time and actions', scope: 'page', action: 'region:bar' },
  { keys: ['q'], label: 'Go to the query bar', scope: 'page', action: 'region:query' },
  { keys: ['c'], label: 'Go to the chart', scope: 'page', action: 'region:chart' },
  { keys: ['f'], label: 'Go to the fields (on a narrow window: open or close the drawer)', scope: 'page', action: 'region:fields' },
  { keys: ['l'], label: 'Go to the list', scope: 'page', action: 'region:list' },
  { keys: ['r'], label: 'Go to the open record', scope: 'page', action: 'region:record' },
  { keys: ['v'], label: 'Switch between the logs and the services', scope: 'page', action: 'view' },
  { keys: ['s'], label: 'Open the saved searches', scope: 'page', action: 'saved' },
  { keys: ['y'], label: 'Copy a link to this view', scope: 'page', action: 'link' },
];

/** The saved searches (the page's own), and the shared menus and dialogs, as the page registers them. */
export const OTHER_SHORTCUTS: readonly Shortcut[] = [
  { keys: ['ArrowUp', 'ArrowDown', 'Enter'], label: 'Choose in a menu; a letter jumps to an item', scope: 'menu' },
  { keys: ['Escape'], label: 'Close the menu, panel or dialog', scope: 'dialog' },
  { keys: ['ArrowUp', 'ArrowDown'], label: 'Move between saved searches', scope: 'saved' },
  { keys: ['F2'], label: 'Rename the saved search', scope: 'saved' },
  { keys: ['Delete'], label: 'Delete the saved search', scope: 'saved' },
];

/** Keys as people read them: `ArrowDown` is ↓, `PageDown` is Page Down. */
const KEY_WORDS: Record<string, string> = {
  ArrowUp: '↑',
  ArrowDown: '↓',
  ArrowLeft: '←',
  ArrowRight: '→',
  PageUp: 'Page Up',
  PageDown: 'Page Down',
  ContextMenu: 'Menu',
};

export function keyWords(key: string): string {
  return KEY_WORDS[key] ?? key;
}

export const SCOPE_WORDS: Record<Scope, string> = {
  page: 'Anywhere (not while typing)',
  list: 'In the list',
  record: 'In the record',
  fields: 'In the fields',
  query: 'In the query bar, writing a condition',
  text: 'In the free-text box',
  chart: "In the chart's field picker",
  menu: 'In a menu',
  dialog: 'In a panel or dialog',
  saved: 'In the saved searches',
  services: 'In the services view',
};

// ---------------------------------------------------------------------------
// Matching a key press

export interface KeyPress {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  defaultPrevented: boolean;
  target: EventTarget | null;
}

/** Where typing a character must type it: text inputs, and menus and comboboxes, whose letters jump. */
export function isTypingTarget(t: EventTarget | null): boolean {
  if (!t || typeof (t as Element).closest !== 'function') return false;
  const el = t as HTMLElement;
  if (el.isContentEditable) return true;
  if (el.closest('textarea, select, [contenteditable=""], [contenteditable="true"], [role="menu"], [role="combobox"], [role="textbox"]')) return true;
  const input = el.closest('input');
  if (!input) return false;
  const kind = (input.getAttribute('type') ?? 'text').toLowerCase();
  return !['button', 'checkbox', 'radio', 'submit', 'reset', 'range', 'color', 'file'].includes(kind);
}

/** The page shortcut of a key press, or `null` when the page must leave the key alone. */
export function pageShortcutOf(e: KeyPress, all: readonly PageShortcut[] = PAGE_SHORTCUTS): PageShortcut | null {
  if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return null;
  if (isTypingTarget(e.target)) return null;
  return all.find((s) => s.keys.includes(e.key)) ?? null;
}
