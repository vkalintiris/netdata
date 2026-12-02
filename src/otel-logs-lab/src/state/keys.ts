// The registry of keys (design 3.10): every feature registers the keys it handles, and the page's sheet of
// shortcuts reads them. One registry, so the sheet lists what the code does and clashes can be found.
//
// A feature registers at mount with `useShortcuts([...])` (or `registerShortcut` outside React); the sheet
// reads `useRegisteredShortcuts()`. A shortcut registered by several mounted pieces (every menu registers the
// menu's keys) is listed once, until the last of them removes it.
//
// A view over the list (`around`, `similar`) is a scope of its own: while one is shown the list stays mounted
// but hidden, so its keys are not active and are not listed (`useListViewShown`).

import { useEffect, useSyncExternalStore } from 'react';

/**
 * Where a key acts: `page` anywhere outside text inputs; the others while that region (or view, or the open
 * menu or dialog) has the focus.
 */
export type Scope =
  | 'page'
  | 'list'
  | 'around'
  | 'similar'
  | 'record'
  | 'fields'
  | 'query'
  | 'text'
  | 'chart'
  | 'menu'
  | 'dialog'
  | 'saved'
  | 'services';

export interface Shortcut {
  /** As `KeyboardEvent.key` shows them, or a combination written for people ("Shift+F10"). */
  keys: readonly string[];
  label: string;
  scope: Scope;
}

/** Each registered shortcut with the number of pieces that registered it. */
const all = new Map<Shortcut, number>();
const listeners = new Set<() => void>();
let snapshot: readonly Shortcut[] = [];
/** Views over the list shown now (one at a time on the page; counted, so that a remount cannot undo another). */
let viewsShown = 0;

function changed(): void {
  const out: Shortcut[] = [];
  for (const s of all.keys()) if (viewsShown === 0 || s.scope !== 'list') out.push(s);
  snapshot = out;
  for (const l of [...listeners]) l();
}

/** Adds a shortcut to the sheet; returns its removal. The same shortcut registered twice is listed once. */
export function registerShortcut(s: Shortcut): () => void {
  const n = all.get(s) ?? 0;
  all.set(s, n + 1);
  if (n === 0) changed();
  let removed = false;
  return () => {
    if (removed) return;
    removed = true;
    const left = (all.get(s) ?? 1) - 1;
    if (left > 0) all.set(s, left);
    else {
      all.delete(s);
      changed();
    }
  };
}

/** Marks a view over the list as shown: the hidden list's keys are not active meanwhile. Returns the undo. */
export function showListView(): () => void {
  viewsShown++;
  changed();
  let undone = false;
  return () => {
    if (undone) return;
    undone = true;
    viewsShown--;
    changed();
  };
}

/** The frame calls this with whether a view over the list is shown in place of the list. */
export function useListViewShown(shown: boolean): void {
  useEffect(() => (shown ? showListView() : undefined), [shown]);
}

/** The active shortcuts: every registered one, except the list's while a view over it is shown. */
export function registeredShortcuts(): readonly Shortcut[] {
  return snapshot;
}

export function subscribeShortcuts(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

/** Registers a feature's shortcuts while it is mounted. `list` should be a module constant. */
export function useShortcuts(list: readonly Shortcut[]): void {
  useEffect(() => {
    const offs = list.map(registerShortcut);
    return () => {
      for (const off of offs) off();
    };
  }, [list]);
}

/** The active shortcuts, for the sheet. */
export function useRegisteredShortcuts(): readonly Shortcut[] {
  return useSyncExternalStore(subscribeShortcuts, registeredShortcuts, registeredShortcuts);
}

/**
 * Two entries that would both act on one key press: the same key in the same scope, or a page key that a
 * region also uses (a page key acts everywhere outside text inputs).
 */
export function clashes(list: readonly Shortcut[]): { key: string; a: Shortcut; b: Shortcut }[] {
  const out: { key: string; a: Shortcut; b: Shortcut }[] = [];
  for (let i = 0; i < list.length; i++)
    for (let j = i + 1; j < list.length; j++) {
      const a = list[i]!;
      const b = list[j]!;
      if (a.scope !== b.scope && a.scope !== 'page' && b.scope !== 'page') continue;
      for (const k of a.keys) if (b.keys.includes(k)) out.push({ key: k, a, b });
    }
  return out;
}
