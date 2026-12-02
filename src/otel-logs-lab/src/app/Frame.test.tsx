// @vitest-environment jsdom
// The frame with stand-in features in every slot: a view of the `listview` slot shows over the list, and the
// list stays mounted under it, hidden (not painted, out of the Tab order and of the accessibility tree), so
// that the store of loaded rows keeps its rows and closing the view shows the list where it was.

import { vi } from 'vitest';

vi.mock('./slots', async () => {
  const { createElement, useEffect, useRef } = await import('react');
  const { rowsStore } = await import('../state/rows');
  const row = (id: string) => ({ row: { id, t: '1', t_source: 'record' as const, resource: 0, scope: 0, level: 'info' as const, fields: [] }, resource: [], scope: { name: '', version: '', attributes: [] } });
  function TestList() {
    const ref = useRef<HTMLDivElement>(null);
    useEffect(() => {
      listLife.mounts++;
      rowsStore().publish('q', [row('a'), row('b')]);
      return () => {
        listLife.unmounts++;
        rowsStore().clear();
      };
    }, []);
    return createElement('div', { ref, 'data-testid': 'test-list', className: 'h-full overflow-auto' }, createElement('button', { type: 'button', 'data-testid': 'row-button' }, 'a row'));
  }
  const nothing = () => null;
  const view = () => createElement('div', { 'data-testid': 'test-view' }, 'a view');
  const fill = (slot: string) => [{ slot, order: 0, Component: nothing }];
  return {
    SLOT_NAMES: ['bar', 'live', 'tools', 'query', 'notice', 'chart', 'fields', 'list', 'listview', 'record', 'services'],
    contributions: () => ({
      bar: fill('bar'),
      live: fill('live'),
      tools: fill('tools'),
      query: fill('query'),
      notice: fill('notice'),
      chart: fill('chart'),
      fields: fill('fields'),
      list: [{ slot: 'list', order: 0, Component: TestList }],
      listview: [{ slot: 'listview', order: 0, Component: view, view: 'test' }],
      record: fill('record'),
      services: fill('services'),
    }),
  };
});

const listLife = vi.hoisted(() => ({ mounts: 0, unmounts: 0 }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { TooltipProvider } from '../components/ui/Tooltip';
import { openListView } from '../state/actions';
import { registeredShortcuts, registerShortcut } from '../state/keys';
import { rowsStore } from '../state/rows';
import { addressStore } from '../state/store';
import { Frame } from './Frame';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | null = null;
let el: HTMLElement;

async function open(search: string) {
  window.history.replaceState(null, '', `/${search}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () =>
    root!.render(
      <TooltipProvider>
        <Frame />
      </TooltipProvider>,
    ),
  );
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  listLife.mounts = 0;
  listLife.unmounts = 0;
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;

describe('a view over the list', () => {
  it('shows over the list, which stays mounted, hidden, with its rows and its place', async () => {
    await open('?v=1');
    expect(listLife).toEqual({ mounts: 1, unmounts: 0 });
    const scroller = q('test-list')!;
    scroller.scrollTop = 120;
    expect(rowsStore().get().rows).toHaveLength(2);

    await act(async () => openListView('test'));
    expect(q('test-view')).not.toBeNull();
    expect(listLife).toEqual({ mounts: 1, unmounts: 0 });
    expect(rowsStore().get().rows).toHaveLength(2);
    // Hidden: not painted, inert (out of the Tab order and the accessibility tree).
    const hidden = scroller.closest('[data-list-hidden]') as HTMLElement;
    expect(hidden.className).toContain('invisible');
    expect(hidden.hasAttribute('inert')).toBe(true);
    expect(q('row-button')!.closest('[inert]')).toBe(hidden);

    await act(async () => openListView(null));
    expect(q('test-view')).toBeNull();
    expect(listLife).toEqual({ mounts: 1, unmounts: 0 });
    expect(q('test-list')).toBe(scroller);
    expect(scroller.scrollTop).toBe(120);
    expect(scroller.closest('[data-list-hidden]')).toBeNull();
    expect(q('row-button')!.closest('[inert]')).toBeNull();
  });

  it('opened by the address, the list under it is mounted and hidden from the start', async () => {
    await open('?v=1&lv=test');
    expect(q('test-view')).not.toBeNull();
    expect(listLife.mounts).toBe(1);
    expect(q('test-list')!.closest('[inert]')).not.toBeNull();
    expect(addressStore().get().address.lv).toBe('test');
  });

  it("while it is shown, the list's keys are not active and not listed", async () => {
    const listKey = { keys: ['ArrowDown'], label: 'Next row', scope: 'list' as const };
    const off = registerShortcut(listKey);
    await open('?v=1');
    expect(registeredShortcuts()).toContain(listKey);
    await act(async () => openListView('test'));
    expect(registeredShortcuts()).not.toContain(listKey);
    await act(async () => openListView(null));
    expect(registeredShortcuts()).toContain(listKey);
    off();
  });

  it('an unknown view leaves the list shown', async () => {
    await open('?v=1&lv=nope');
    expect(q('test-view')).toBeNull();
    expect(q('test-list')!.closest('[inert]')).toBeNull();
  });
});

describe('the notices above an open record', () => {
  // The emulation has no layout: a stand-in observer reports the heights the notices take.
  const observers: ResizeObserverCallback[] = [];
  const saved = globalThis.ResizeObserver;
  beforeAll(() => {
    globalThis.ResizeObserver = class {
      constructor(cb: ResizeObserverCallback) {
        observers.push(cb);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    } as unknown as typeof ResizeObserver;
  });
  afterAll(() => {
    globalThis.ResizeObserver = saved;
  });
  const report = async (height: number) =>
    act(async () => {
      for (const cb of observers) cb([{ contentRect: { height } } as ResizeObserverEntry], {} as ResizeObserver);
    });
  const notice = () => el.querySelector<HTMLElement>('[data-slot="notice"]')!;

  it('keep their tallest height while the record is open, so that a notice that goes does not move it', async () => {
    await open('?v=1&rec=r1');
    await report(35);
    expect(notice().style.minHeight).toBe('35px');
    // The notice went (a search that matches again): its place stays while the record is open.
    await report(0);
    expect(notice().style.minHeight).toBe('35px');
    await act(async () => addressStore().set('record', { rec: null }));
    expect(notice().style.minHeight).toBe('');
  });
});
