// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { addressStore } from '../state/store';
import { LABEL_MAX, labelOf, ValueMenu } from './ValueMenu';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

async function openMenu(node: React.ReactNode): Promise<string[]> {
  const el = document.createElement('div');
  document.body.append(el);
  const root = createRoot(el);
  await act(async () => root.render(node));
  const trigger = el.querySelector('button')!;
  // Radix opens on a pointer press or on Enter.
  await act(async () => {
    trigger.focus();
    trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  const items = [...document.querySelectorAll('[role="menuitem"]')].map((i) => i.textContent ?? '');
  await act(async () => root.unmount());
  el.remove();
  return items;
}

describe('the value menu', () => {
  it('clips a long value in its label; the actions use the value whole', async () => {
    window.history.replaceState(null, '', '/?v=1');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const long = 'x'.repeat(5000);
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    await act(async () => root.render(<ValueMenu fieldKey="attributes.a" value={long}><button type="button">x</button></ValueMenu>));
    await act(async () => {
      const trigger = el.querySelector('button')!;
      trigger.focus();
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    const label = document.querySelector('[role="menu"]')!.firstElementChild!.textContent!;
    expect(label).toBe(`a = ${'x'.repeat(LABEL_MAX)}…`);
    const include = [...document.querySelectorAll('[role="menuitem"]')].find((i) => i.textContent === 'Include') as HTMLElement;
    await act(async () => include.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'attributes.a', op: 'in', values: [long] }]);
    await act(async () => root.unmount());
    el.remove();
  });

  it('cuts a label at a character, never inside one', () => {
    expect(labelOf('short')).toBe('short');
    const emoji = `${'a'.repeat(LABEL_MAX - 1)}😀tail`;
    expect(labelOf(emoji)).toBe(`${'a'.repeat(LABEL_MAX - 1)}…`);
  });

  it('offers no exact condition for a value cut at 256 bytes (R10): lines containing its text', async () => {
    window.history.replaceState(null, '', '/?v=1');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const start = 'y'.repeat(256);
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    await act(async () => root.render(<ValueMenu fieldKey="attributes.url" value={start} cut fieldActions={false}><button type="button">x</button></ValueMenu>));
    await act(async () => {
      const trigger = el.querySelector('button')!;
      trigger.focus();
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    const items = [...document.querySelectorAll('[role="menuitem"]')] as HTMLElement[];
    expect(items.map((i) => i.textContent)).toEqual(['Lines containing this text', 'Cut at 256 bytes: no exact condition', 'Copy the shown text']);
    await act(async () => items[0]!.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'attributes.url', op: 'contains', value: start }]);
    await act(async () => root.unmount());
    el.remove();
  });

  it('offers only Copy for values that are not query keys', async () => {
    expect(await openMenu(<ValueMenu fieldKey="time" value="2026-11-30 08:34:56.123" actions="copy"><button type="button">t</button></ValueMenu>)).toEqual(['Copy']);
  });

  it('offers the query actions for a value of a key', async () => {
    const items = await openMenu(<ValueMenu fieldKey="attributes.a" value="x"><button type="button">x</button></ValueMenu>);
    expect(items.slice(0, 4)).toEqual(['Include', 'Exclude', 'Only this', 'Copy value']);
  });

  it('opens at a point when the caller says so, and says when it closes', async () => {
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    const onOpenChange = vi.fn();
    await act(async () => root.render(<ValueMenu fieldKey="attributes.a" value="x" open at={{ x: 40, y: 50 }} onOpenChange={onOpenChange} />));
    const items = [...document.querySelectorAll('[role="menuitem"]')].map((i) => i.textContent ?? '');
    expect(items.slice(0, 4)).toEqual(['Include', 'Exclude', 'Only this', 'Copy value']);
    await act(async () => document.querySelector('[role="menu"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    await act(async () => root.unmount());
    el.remove();
  });
});

describe('a level value', () => {
  it('offers "This level and above", which writes level gte', async () => {
    const { atLeastLevel } = await import('../state/query');
    const items = await openMenu(<ValueMenu fieldKey="level" value="warn"><button type="button">w</button></ValueMenu>);
    expect(items.slice(0, 5)).toEqual(['Include', 'Exclude', 'Only this', 'This level and above', 'Copy value']);
    expect(atLeastLevel([{ key: 'level', op: 'in', values: ['error'] }], 'warn')).toEqual([{ key: 'level', op: 'gte', value: 'warn' }]);
    expect(atLeastLevel([{ key: 'level', op: 'not_in', values: [null] }], 'warn')).toEqual([
      { key: 'level', op: 'not_in', values: [null] },
      { key: 'level', op: 'gte', value: 'warn' },
    ]);
  });
});

describe('closing', () => {
  it('passes onCloseAutoFocus through, so the caller can keep the focus', async () => {
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    const onCloseAutoFocus = vi.fn((e: Event) => e.preventDefault());
    let open = true;
    const render = () => root.render(<ValueMenu fieldKey="attributes.a" value="x" open={open} at={{ x: 1, y: 1 }} onOpenChange={(o) => (open = o)} onCloseAutoFocus={onCloseAutoFocus} />);
    await act(async () => render());
    open = false;
    await act(async () => render());
    await act(async () => new Promise((r) => setTimeout(r, 0)));
    expect(onCloseAutoFocus).toHaveBeenCalled();
    await act(async () => root.unmount());
    el.remove();
  });

  it('gives the focus back the moment Escape closes it, so Enter pressed in the same tick reaches the caller', async () => {
    const el = document.createElement('div');
    document.body.append(el);
    const target = document.createElement('div');
    target.tabIndex = -1;
    document.body.append(target);
    const keys: string[] = [];
    target.addEventListener('keydown', (e) => keys.push(e.key));
    const root = createRoot(el);
    let open = true;
    const render = () =>
      root.render(
        <ValueMenu
          fieldKey="attributes.a"
          value="x"
          open={open}
          at={{ x: 1, y: 1 }}
          onOpenChange={(o) => {
            open = o;
            render();
          }}
          returnFocusTo={() => target}
        />,
      );
    await act(async () => render());
    const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
    expect(menu.contains(document.activeElement)).toBe(true);
    act(() => {
      (document.activeElement ?? menu).dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(keys).toEqual(['Enter']);
    expect(document.querySelector('[role="menu"]')).toBeNull();
    // Radix's own return of the focus, a task later, does not take it away again.
    await act(async () => new Promise((r) => setTimeout(r, 10)));
    expect(document.activeElement).toBe(target);
    await act(async () => root.unmount());
    el.remove();
    target.remove();
  });

  it('gives the focus back to its trigger at once by default', async () => {
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    await act(async () =>
      root.render(
        <ValueMenu fieldKey="attributes.a" value="x">
          <button type="button">x</button>
        </ValueMenu>,
      ),
    );
    const trigger = el.querySelector('button')!;
    await act(async () => {
      trigger.focus();
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(document.querySelector('[role="menu"]')!.contains(document.activeElement)).toBe(true);
    act(() => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })));
    expect(document.activeElement).toBe(trigger);
    await act(async () => root.unmount());
    el.remove();
  });
});
