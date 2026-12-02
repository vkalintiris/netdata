// @vitest-environment jsdom
// Where the focus goes when a dialog closes: back where it was before the dialog, also when the dialog was
// opened from a menu that closed meanwhile, or by a key, with no trigger, and its content took the focus.

import { act, useSyncExternalStore } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { Dialog, DialogContent } from './Dialog';
import { Popover, PopoverContent, PopoverTrigger } from './Popover';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

beforeAll(() => {
  // Radix's popper measures its content.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

/** A dialog opened from anywhere, as the page's dialogs are (`features/page/ui.ts`): no trigger. */
let shown = false;
const listeners = new Set<() => void>();
function show(open: boolean) {
  shown = open;
  for (const l of [...listeners]) l();
}
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};

function TheDialog({ autoFocus = false }: { autoFocus?: boolean }) {
  const open = useSyncExternalStore(subscribe, () => shown);
  return (
    <Dialog open={open} onOpenChange={show}>
      <DialogContent title="A dialog">
        {autoFocus ? <input aria-label="A name" autoFocus /> : <button type="button">Inside</button>}
      </DialogContent>
    </Dialog>
  );
}

let root: Root | null = null;
let el: HTMLElement;

async function render(node: React.ReactNode) {
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () => root!.render(node));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  el.remove();
  document.body.innerHTML = '';
  shown = false;
});

// The dialog's content, not the menu's (Radix's popover content is a dialog too, without a title).
const dialog = () => document.querySelector('[role="dialog"][aria-labelledby]');

async function escape() {
  await act(async () => (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })));
  await act(async () => new Promise((r) => setTimeout(r, 20)));
}

describe('the focus after a dialog', () => {
  it('a tool of a menu opened a dialog: closing it gives the focus to the menu’s button', async () => {
    await render(
      <>
        <Popover>
          <PopoverTrigger data-testid="menu">Tools</PopoverTrigger>
          <PopoverContent label="Tools">
            <button type="button" data-testid="tool" onClick={() => show(true)}>
              A tool
            </button>
          </PopoverContent>
        </Popover>
        <TheDialog />
      </>,
    );
    const menu = document.querySelector<HTMLElement>('[data-testid="menu"]')!;
    await act(async () => menu.click());
    const tool = document.querySelector<HTMLElement>('[data-testid="tool"]')!;
    await act(async () => tool.focus());
    await act(async () => tool.click());
    await act(async () => new Promise((r) => setTimeout(r, 20)));
    expect(dialog()).not.toBeNull();
    expect(document.querySelector('[data-testid="tool"]')).toBeNull();
    await escape();
    expect(dialog()).toBeNull();
    expect(document.activeElement).toBe(menu);
  });

  it('opened by a key while the list had the focus, its content taking the focus: closing it gives the list the focus back', async () => {
    await render(
      <>
        <div role="listbox" tabIndex={0} aria-label="Log records" />
        <TheDialog autoFocus />
      </>,
    );
    const list = document.querySelector<HTMLElement>('[role="listbox"]')!;
    await act(async () => list.focus());
    await act(async () => show(true));
    expect(document.activeElement?.getAttribute('aria-label')).toBe('A name');
    await escape();
    expect(dialog()).toBeNull();
    expect(document.activeElement).toBe(list);
  });
});
