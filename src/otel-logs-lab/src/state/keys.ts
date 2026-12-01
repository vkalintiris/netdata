// The registry of keys (design 3.10): every feature registers the keys it handles, and the page's sheet of
// shortcuts reads them. One registry, so the sheet lists what the code does and clashes can be found.
//
// A feature registers at mount with `useShortcuts([...])` (or `registerShortcut` outside React); the sheet
// reads `useRegisteredShortcuts()`.

import { useEffect, useSyncExternalStore } from 'react';

/** Where a key acts: `page` anywhere outside text inputs; the others while that region has the focus. */
export type Scope = 'page' | 'list' | 'record' | 'fields' | 'query' | 'text' | 'chart' | 'menu' | 'dialog' | 'saved' | 'services';

export interface Shortcut {
  /** As `KeyboardEvent.key` shows them, or a combination written for people ("Shift+F10"). */
  keys: readonly string[];
  label: string;
  scope: Scope;
}

const all = new Set<Shortcut>();
const listeners = new Set<() => void>();
let snapshot: readonly Shortcut[] = [];

function changed(): void {
  snapshot = [...all];
  for (const l of [...listeners]) l();
}

/** Adds a shortcut to the sheet; returns its removal. */
export function registerShortcut(s: Shortcut): () => void {
  all.add(s);
  changed();
  return () => {
    if (all.delete(s)) changed();
  };
}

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

/** Every registered shortcut, for the sheet. */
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
