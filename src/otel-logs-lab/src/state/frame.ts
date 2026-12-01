// The frame's state that is not in the address: the fields drawer of narrow windows, and moving the focus
// to a region. Features (the page's keys) operate the frame through these instead of clicking its buttons.

import { useSyncExternalStore } from 'react';

/** The regions of the page that can take the focus (`data-region` in the frame). */
export const REGIONS = ['bar', 'query', 'notice', 'chart', 'fields', 'list', 'record', 'services'] as const;
export type Region = (typeof REGIONS)[number];

let drawerOpen = false;
const listeners = new Set<() => void>();

function setDrawer(open: boolean): void {
  if (open === drawerOpen) return;
  drawerOpen = open;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const get = () => drawerOpen;

/** The fields drawer (narrow windows only): open or not, and its setter. */
export function useFieldsDrawer(): [boolean, (open: boolean) => void] {
  return [useSyncExternalStore(subscribe, get, get), setDrawer];
}

export function openFieldsDrawer(open: boolean): void {
  setDrawer(open);
}

export function toggleFieldsDrawer(): void {
  setDrawer(!drawerOpen);
}

/**
 * Moves the focus to a region; `false` when it is not on the page (the record when none is open, the
 * fields while folded: open the drawer first).
 */
export function focusRegion(name: Region): boolean {
  const el = document.querySelector<HTMLElement>(`[data-region="${name}"]`);
  if (!el) return false;
  el.focus();
  return true;
}
