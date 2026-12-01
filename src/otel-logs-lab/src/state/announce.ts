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
