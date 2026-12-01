// The panel's writes to its own address parameters, `pin` and `open` (owner `fields`).

import { useMemo } from 'react';
import { useOwnParams } from '../../state/store';
import { togglePin } from './model';

export interface PanelActions {
  isOpen(path: string): boolean;
  isPinned(path: string): boolean;
  toggleOpen(path: string): void;
  togglePin(path: string): void;
}

/** `shownDefaults`: the default pins the range has, kept when the user pins a first field of their own. */
export function usePanelActions(shownDefaults: readonly string[]): PanelActions {
  const [own, set] = useOwnParams('fields');
  const { pin, open } = own;
  return useMemo(
    () => ({
      isOpen: (p) => open.includes(p),
      isPinned: (p) => pin.includes(p),
      toggleOpen: (p) => set({ open: open.includes(p) ? open.filter((x) => x !== p) : [...open, p] }),
      togglePin: (p) => set({ pin: togglePin(pin, shownDefaults, p) }),
    }),
    [pin, open, set, shownDefaults],
  );
}
