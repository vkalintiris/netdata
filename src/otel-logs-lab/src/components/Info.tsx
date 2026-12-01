// An info mark: a small "i" that opens a short explanation. For texts that must not take room on the page
// (what the free text searches, what following live costs). Reachable with Tab; Enter or Space opens it.

import type { ReactNode } from 'react';
import { Popover, PopoverContent, PopoverTrigger } from './ui/Popover';

export function Info({ label, children }: { /** What it explains, for screen readers ("About the free text"). */ label: string; children: ReactNode }) {
  return (
    <Popover>
      <PopoverTrigger
        type="button"
        aria-label={label}
        className="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full border border-line text-[10px] leading-none text-muted hover:text-fg"
      >
        i
      </PopoverTrigger>
      <PopoverContent label={label}>
        <div className="max-w-xs text-xs">{children}</div>
      </PopoverContent>
    </Popover>
  );
}
