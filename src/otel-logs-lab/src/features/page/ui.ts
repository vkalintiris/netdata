// Which of the page's dialogs is open. The buttons live in the `tools` slot, which on narrow windows is a menu
// that unmounts when it closes; the dialogs and the keys live in the `notice` slot, which is always there.

import { useSyncExternalStore } from 'react';

export type PageDialog = { kind: 'saved' } | { kind: 'help' } | { kind: 'link'; url: string } | null;

let dialog: PageDialog = null;
const listeners = new Set<() => void>();

export function openDialog(d: PageDialog): void {
  dialog = d;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const get = () => dialog;

export function currentDialog(): PageDialog {
  return dialog;
}

export function usePageDialog(): PageDialog {
  return useSyncExternalStore(subscribe, get, get);
}
