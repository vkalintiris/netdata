// The frame's state that is not in the address: the fields drawer of narrow windows, and moving the focus
// to a region. Features (the page's keys) operate the frame through these instead of clicking its buttons.

import { useEffect, useState, useSyncExternalStore } from 'react';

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

/** Narrow windows fold the fields into a drawer, open the record over the list, and keep the bar one row. */
export function useNarrow(query = '(max-width: 1023px)'): boolean {
  const [narrow, setNarrow] = useState(() => (typeof window !== 'undefined' && window.matchMedia?.(query).matches) || false);
  useEffect(() => {
    const m = window.matchMedia?.(query);
    if (!m) return;
    const on = () => setNarrow(m.matches);
    m.addEventListener('change', on);
    return () => m.removeEventListener('change', on);
  }, [query]);
  return narrow;
}

// ---------------------------------------------------------------------------
// The widths of the fields and record panels, kept in this browser.

export type Panel = 'fields' | 'record';

export const PANEL_BOUNDS: Record<Panel, { min: number; max: number; default: number }> = {
  fields: { min: 200, max: 640, default: 288 },
  record: { min: 320, max: 1100, default: 448 },
};

const WIDTH_KEY = (p: Panel) => `otel-logs-lab.width.${p}`;
const widths: Partial<Record<Panel, number>> = {};
const widthListeners = new Set<() => void>();

function storedWidth(p: Panel): number {
  const b = PANEL_BOUNDS[p];
  try {
    const v = Number(localStorage.getItem(WIDTH_KEY(p)));
    if (Number.isFinite(v) && v >= b.min && v <= b.max) return v;
  } catch {
    // Storage may be blocked: the default width.
  }
  return b.default;
}

export function panelWidth(p: Panel): number {
  return (widths[p] ??= storedWidth(p));
}

/** Sets a panel's width within its bounds, and keeps it in this browser. */
export function setPanelWidth(p: Panel, w: number): void {
  const b = PANEL_BOUNDS[p];
  const v = Math.round(Math.min(b.max, Math.max(b.min, w)));
  if (v === panelWidth(p)) return;
  widths[p] = v;
  try {
    localStorage.setItem(WIDTH_KEY(p), String(v));
  } catch {
    // The width then lasts for this visit.
  }
  for (const l of [...widthListeners]) l();
}

const subscribeWidths = (l: () => void) => {
  widthListeners.add(l);
  return () => {
    widthListeners.delete(l);
  };
};

export function usePanelWidth(p: Panel): [number, (w: number) => void] {
  const get = () => panelWidth(p);
  return [useSyncExternalStore(subscribeWidths, get, get), (w: number) => setPanelWidth(p, w)];
}
