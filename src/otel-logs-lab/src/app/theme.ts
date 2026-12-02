// Light and dark: the system's choice unless the viewer picked one, kept in this browser only. The viewer
// can go back to following the system.

import { useEffect, useState, useSyncExternalStore } from 'react';

export type Theme = 'light' | 'dark';
/** What the viewer chose: a theme, or to follow the system. */
export type ThemeChoice = Theme | 'system';

const KEY = 'otel-logs-lab.theme';

function stored(): ThemeChoice {
  try {
    const v = localStorage.getItem(KEY);
    return v === 'light' || v === 'dark' ? v : 'system';
  } catch {
    return 'system';
  }
}

const DARK = '(prefers-color-scheme: dark)';

function system(): Theme {
  return window.matchMedia?.(DARK).matches ? 'dark' : 'light';
}

let choice: ThemeChoice | null = null;
const listeners = new Set<() => void>();

const getChoice = (): ThemeChoice => (choice ??= stored());

/** Sets the viewer's choice (`system` forgets it). */
export function setThemeChoice(c: ThemeChoice): void {
  choice = c;
  try {
    if (c === 'system') localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, c);
  } catch {
    // Storage may be blocked; the choice then lasts for this visit.
  }
  for (const l of [...listeners]) l();
}

/** Another tab of the page changed the choice: this one follows (the `storage` event fires only in the others). */
export function onStorage(e: Pick<StorageEvent, 'key'>): void {
  if (e.key !== KEY && e.key !== null) return;
  const next = stored();
  if (next === choice) return;
  choice = next;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  if (listeners.size === 0 && typeof window !== 'undefined') window.addEventListener('storage', onStorage);
  listeners.add(l);
  return () => {
    listeners.delete(l);
    if (listeners.size === 0 && typeof window !== 'undefined') window.removeEventListener('storage', onStorage);
  };
};

/** The viewer's choice and its setter. */
export function useThemeChoice(): [ThemeChoice, (c: ThemeChoice) => void] {
  return [useSyncExternalStore(subscribe, getChoice, getChoice), setThemeChoice];
}

/** The theme in effect (the choice, or the system's), applied to the page; the setter picks a theme. */
export function useTheme(): [Theme, (t: Theme) => void] {
  const [c] = useThemeChoice();
  const [sys, setSys] = useState<Theme>(system);
  useEffect(() => {
    const m = window.matchMedia?.(DARK);
    if (!m) return;
    const on = () => setSys(m.matches ? 'dark' : 'light');
    m.addEventListener('change', on);
    return () => m.removeEventListener('change', on);
  }, []);
  const theme = c === 'system' ? sys : c;
  useEffect(() => {
    document.documentElement.classList.toggle('dark', theme === 'dark');
  }, [theme]);
  return [theme, setThemeChoice];
}

export { useNarrow } from '../state/frame';
