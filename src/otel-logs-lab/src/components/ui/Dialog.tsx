// A dialog on Radix's; `side` makes it a drawer (the fields panel on narrow windows).

import * as D from '@radix-ui/react-dialog';
import { useEffect, useLayoutEffect, useRef, type ComponentProps, type ReactNode, type RefObject } from 'react';
import { useShortcuts } from '../../state/keys';
import { CLOSE_KEYS } from './keys';

/** Radix's dialog root; every dialog registers Escape, listed once however many there are. */
export function Dialog(props: ComponentProps<typeof D.Root>) {
  useShortcuts(CLOSE_KEYS);
  useEffect(watchFocus, []);
  return <D.Root {...props} />;
}
export const DialogTrigger = D.Trigger;
export const DialogClose = D.Close;

// Where the focus returns when a dialog closes. Radix returns it to the dialog's trigger, or else to what had
// the focus when the content mounted. The page's dialogs open from anywhere, with no trigger, and some take
// the focus as they mount (an input with `autoFocus`), so the last element focused outside every dialog is
// kept here instead.
const MODAL = '[data-modal-dialog]';
let focusedOutside: HTMLElement | null = null;
let watchers = 0;

const noteFocus = (e: FocusEvent) => {
  const t = e.target;
  if (t instanceof HTMLElement && !t.closest(MODAL)) focusedOutside = t;
};

function watchFocus() {
  if (watchers++ === 0) document.addEventListener('focusin', noteFocus, true);
  return () => {
    if (--watchers === 0) document.removeEventListener('focusin', noteFocus, true);
  };
}

/**
 * A tool inside a menu (a popover) goes when the menu closes: the menu's button stands for it. `closest` also
 * walks a menu already taken out of the page.
 */
function returnTarget(el: HTMLElement | null): HTMLElement | null {
  const menu = el?.closest<HTMLElement>('[role="dialog"][id]');
  if (!el || !menu) return el;
  return document.querySelector<HTMLElement>(`[aria-controls="${CSS.escape(menu.id)}"]`) ?? el;
}

/** Inside Radix's content, so mounted each time the dialog opens, before Radix moves the focus itself. */
function RememberReturn({ backRef }: { backRef: RefObject<HTMLElement | null> }) {
  useLayoutEffect(() => {
    backRef.current = returnTarget(focusedOutside);
  }, [backRef]);
  return null;
}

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
  const back = useRef<HTMLElement | null>(null);
  const width = size === 'wide' ? 'w-[min(96vw,72rem)]' : 'w-[min(90vw,40rem)]';
  const place = side
    ? `fixed inset-y-0 ${side === 'left' ? 'left-0' : 'right-0'} w-[min(90vw,24rem)] overflow-auto`
    : `fixed left-1/2 top-1/2 max-h-[85vh] ${width} -translate-x-1/2 -translate-y-1/2 overflow-auto rounded-md`;
  return (
    <D.Portal>
      <D.Overlay className="fixed inset-0 z-40 bg-black/30" />
      <D.Content
        className={`${place} z-50 border border-line bg-panel p-3 text-fg shadow-xl`}
        aria-describedby={undefined}
        data-modal-dialog=""
        onCloseAutoFocus={(e) => {
          const to = back.current;
          if (!to?.isConnected) return;
          e.preventDefault();
          to.focus();
        }}
      >
        <RememberReturn backRef={back} />
        <D.Title className="mb-2 text-sm font-semibold">{title}</D.Title>
        {children}
      </D.Content>
    </D.Portal>
  );
}
