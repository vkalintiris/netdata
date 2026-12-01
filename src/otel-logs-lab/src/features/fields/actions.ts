// The panel's writes to its own address parameters, `pin` and `open` (owner `fields`). Pinning follows the
// shared rule of `state/pins.ts`, the same as the value menu's.

import { useMemo } from 'react';
import { usePinToggle } from '../../state/pins';
import { useOwnParams } from '../../state/store';
import type { Place } from './model';

export interface PanelActions {
  isOpen(path: string): boolean;
  isPinned(path: string): boolean;
  /** `from`: the list the field was opened in, where its values then show. */
  toggleOpen(path: string, from?: Place): void;
  togglePin(path: string): void;
}

export function usePanelActions(onOpen?: (path: string, from: Place) => void): PanelActions {
  const [own, set] = useOwnParams('fields');
  const { pin, open } = own;
  const pinToggle = usePinToggle();
  return useMemo(
    () => ({
      isOpen: (p) => open.includes(p),
      isPinned: (p) => pin.includes(p),
      toggleOpen: (p, from) => {
        if (open.includes(p)) return set({ open: open.filter((x) => x !== p) });
        if (from) onOpen?.(p, from);
        set({ open: [...open, p] });
      },
      togglePin: pinToggle,
    }),
    [pin, open, set, pinToggle, onOpen],
  );
}
