// One polite live region for the page: features say short things there (a count finished, a field opened)
// instead of each keeping its own. `LiveRegion` (in the page frame) renders it.

import { useSyncExternalStore } from 'react';

let text = '';
let serial = 0;
const listeners = new Set<() => void>();

/** Says `message` to screen readers, politely. The same message again is said again. */
export function announce(message: string): void {
  serial++;
  // A trailing invisible change makes a repeated message a change of content.
  text = serial % 2 === 0 ? message : `${message}\u200b`;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const get = () => text;

export function useAnnouncement(): string {
  return useSyncExternalStore(subscribe, get, get);
}

// ---------------------------------------------------------------------------
// The visible twin: short confirmations ("Link copied") shown over the page for a moment, never as inline
// text that takes room in a bar.

export interface Toast {
  id: number;
  message: string;
}

let toasts: readonly Toast[] = [];
let toastId = 0;
const toastListeners = new Set<() => void>();

function setToasts(next: readonly Toast[]): void {
  toasts = next;
  for (const l of [...toastListeners]) l();
}

/** Shows `message` over the page for `ms` and says it politely to screen readers. */
export function notify(message: string, ms = 2500): void {
  announce(message);
  const t = { id: ++toastId, message };
  setToasts([...toasts, t].slice(-3));
  setTimeout(() => setToasts(toasts.filter((x) => x !== t)), ms);
}

const subscribeToasts = (l: () => void) => {
  toastListeners.add(l);
  return () => {
    toastListeners.delete(l);
  };
};
const getToasts = () => toasts;

export function useToasts(): readonly Toast[] {
  return useSyncExternalStore(subscribeToasts, getToasts, getToasts);
}
