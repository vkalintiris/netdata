// A dialog on Radix's; `side` makes it a drawer (the fields panel on narrow windows).

import * as D from '@radix-ui/react-dialog';
import type { ComponentProps, ReactNode } from 'react';
import { useShortcuts } from '../../state/keys';
import { CLOSE_KEYS } from './keys';

/** Radix's dialog root; every dialog registers Escape, listed once however many there are. */
export function Dialog(props: ComponentProps<typeof D.Root>) {
  useShortcuts(CLOSE_KEYS);
  return <D.Root {...props} />;
}
export const DialogTrigger = D.Trigger;
export const DialogClose = D.Close;

export function DialogContent({
  title,
  children,
  side,
  size = 'normal',
}: {
  title: string;
  children: ReactNode;
  side?: 'left' | 'right';
  /** `wide`: for tables and patterns with their rows. */
  size?: 'normal' | 'wide';
}) {
  const width = size === 'wide' ? 'w-[min(96vw,72rem)]' : 'w-[min(90vw,40rem)]';
  const place = side
    ? `fixed inset-y-0 ${side === 'left' ? 'left-0' : 'right-0'} w-[min(90vw,24rem)] overflow-auto`
    : `fixed left-1/2 top-1/2 max-h-[85vh] ${width} -translate-x-1/2 -translate-y-1/2 overflow-auto rounded-md`;
  return (
    <D.Portal>
      <D.Overlay className="fixed inset-0 z-40 bg-black/30" />
      <D.Content className={`${place} z-50 border border-line bg-panel p-3 text-fg shadow-xl`} aria-describedby={undefined}>
        <D.Title className="mb-2 text-sm font-semibold">{title}</D.Title>
        {children}
      </D.Content>
    </D.Portal>
  );
}
