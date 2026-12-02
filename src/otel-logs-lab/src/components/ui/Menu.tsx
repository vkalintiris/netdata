// A menu on Radix's dropdown, styled once for the whole page.

import * as DM from '@radix-ui/react-dropdown-menu';
import type { ComponentProps, ReactNode } from 'react';
import { useShortcuts, type Shortcut } from '../../state/keys';

const MENU_KEYS: readonly Shortcut[] = [
  { keys: ['ArrowUp', 'ArrowDown', 'Enter'], label: 'Choose in a menu; a letter jumps to an item', scope: 'menu' },
  { keys: ['Escape'], label: 'Close the menu', scope: 'menu' },
];

/** Radix's menu root; every menu on the page registers the menu's keys, listed once however many there are. */
export function Menu(props: ComponentProps<typeof DM.Root>) {
  useShortcuts(MENU_KEYS);
  return <DM.Root {...props} />;
}

export const MenuTrigger = DM.Trigger;

export function MenuContent({
  children,
  label,
  onCloseAutoFocus,
  onEscapeKeyDown,
}: {
  children: ReactNode;
  label?: string;
  /** Where the focus goes when the menu closes; `event.preventDefault()` keeps it where the caller puts it. */
  onCloseAutoFocus?: (event: Event) => void;
  /** Called on Escape, before the menu closes. */
  onEscapeKeyDown?: (event: KeyboardEvent) => void;
}) {
  return (
    <DM.Portal>
      <DM.Content
        aria-label={label}
        onCloseAutoFocus={onCloseAutoFocus}
        onEscapeKeyDown={onEscapeKeyDown}
        sideOffset={4}
        align="start"
        className="z-50 min-w-44 rounded-md border border-line bg-panel p-1 text-sm text-fg shadow-lg"
      >
        {children}
      </DM.Content>
    </DM.Portal>
  );
}

export function MenuItem({ children, onSelect, disabled }: { children: ReactNode; onSelect: () => void; disabled?: boolean }) {
  return (
    <DM.Item
      disabled={disabled}
      onSelect={onSelect}
      className="cursor-default select-none rounded px-2 py-1 outline-none data-[disabled]:opacity-50 data-[highlighted]:bg-accent data-[highlighted]:text-accent-fg"
    >
      {children}
    </DM.Item>
  );
}

export function MenuSeparator() {
  return <DM.Separator className="my-1 h-px bg-line" />;
}

export function MenuLabel({ children }: { children: ReactNode }) {
  // A long value wraps within a bounded width, so that the menu never fills the screen.
  return <DM.Label className="max-w-xs break-all px-2 py-1 text-xs text-muted">{children}</DM.Label>;
}
