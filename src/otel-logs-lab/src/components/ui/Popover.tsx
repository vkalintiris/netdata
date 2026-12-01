// A popover on Radix's: comboboxes and editors that float over the page.

import * as P from '@radix-ui/react-popover';
import type { ReactNode } from 'react';

export const Popover = P.Root;
export const PopoverTrigger = P.Trigger;
export const PopoverAnchor = P.Anchor;

export function PopoverContent({ children, label }: { children: ReactNode; label?: string }) {
  return (
    <P.Portal>
      <P.Content
        aria-label={label}
        sideOffset={4}
        align="start"
        className="z-50 rounded-md border border-line bg-panel p-2 text-sm text-fg shadow-lg"
      >
        {children}
      </P.Content>
    </P.Portal>
  );
}
