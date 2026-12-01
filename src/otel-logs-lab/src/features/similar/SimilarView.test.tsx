// @vitest-environment jsdom
// The view over the store of loaded rows: patterns with counts "among the N loaded rows", the rows of a
// pattern on click, a row opening the record, and no change of the conditions.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import type { Level, Row } from '../../api/wire';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { addressStore } from '../../state/store';
import { SimilarView } from './SimilarView';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const T0 = 1_796_000_000_000_000_000n;

function lr(i: number, level: Level, service: string | null, body: string): LoadedRow {
  const row: Row = { id: `r${i}`, t: String(T0 - BigInt(i) * 1_000_000_000n), t_source: 'record', resource: 0, scope: 0, level, body, fields: [] };
  return { row, resource: service === null ? [] : [['service.name', service]], scope: { name: '', version: '', attributes: [] } };
}

// The DOM emulation has no layout; the virtual lists measure their box through these.
const sizes = { clientHeight: 600, clientWidth: 800 };
const saved = new Map<string, PropertyDescriptor | undefined>();
beforeAll(() => {
  for (const [k, v] of Object.entries(sizes)) {
    saved.set(k, Object.getOwnPropertyDescriptor(HTMLElement.prototype, k));
    Object.defineProperty(HTMLElement.prototype, k, { configurable: true, get: () => v });
  }
});
afterAll(() => {
  for (const [k, d] of saved) if (d) Object.defineProperty(HTMLElement.prototype, k, d);
});

let root: Root;
let el: HTMLElement;

beforeEach(() => {
  window.history.replaceState(null, '', '/?v=1&w=in,level,error');
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
});

afterEach(() => {
  act(() => root.unmount());
  el.remove();
  act(() => rowsStore().clear());
});

/** Renders, then lets the virtual lists measure and draw. */
async function render() {
  await act(async () => root.render(<SimilarView />));
  await act(async () => new Promise((r) => setTimeout(r, 0)));
}

const text = (sel: string) => [...el.querySelectorAll(sel)].map((e) => e.textContent ?? '');

describe('SimilarView', () => {
  it('groups the loaded rows and shows a pattern’s rows on click', async () => {
    act(() =>
      rowsStore().publish('q1', [
        lr(0, 'error', 'cart', 'connection refused to 10.0.0.1:5432'),
        lr(1, 'info', 'cart', 'GET /api/cart 200 in 4ms'),
        lr(2, 'warn', 'pay', 'connection refused to 10.0.0.2:5432'),
        lr(3, 'error', null, 'connection refused to 10.0.0.3:5432'),
      ]),
    );
    await render();
    expect(el.querySelector('[data-testid=similar-summary]')?.textContent).toContain('2 patterns among the 4 loaded rows');
    expect(text('[data-testid=similar-pattern]')).toEqual(['connection refused to <ip>', 'GET /api/cart <num> in <num>ms']);
    expect(el.querySelector('[data-testid=similar-group]')?.textContent).toContain('3 (75% of the loaded rows)');

    const before = window.location.search;
    await act(async () => (el.querySelector('[data-testid=similar-pattern]') as HTMLButtonElement).click());
    expect(el.querySelectorAll('[data-testid=similar-row]').length).toBe(3);
    expect(el.querySelector('[data-testid=similar-rows]')?.textContent).toContain('3 rows of the 4 loaded rows');
    // A view only: choosing a pattern writes nothing.
    expect(window.location.search).toBe(before);

    await act(async () => (el.querySelectorAll('[data-testid=similar-row]')[1] as HTMLButtonElement).click());
    expect(addressStore().get().address.rec).toBe('r2');
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'in', values: ['error'] }]);
  });

  it('follows the store as rows are added', async () => {
    act(() => rowsStore().publish('q1', [lr(0, 'info', 'a', 'x 1')]));
    await render();
    expect(el.querySelector('[data-testid=similar-summary]')?.textContent).toContain('1 pattern among the 1 loaded rows');
    await act(async () => rowsStore().publish('q1', [lr(0, 'info', 'a', 'x 1'), lr(1, 'info', 'a', 'x 2'), lr(2, 'info', 'a', 'y')]));
    expect(el.querySelector('[data-testid=similar-summary]')?.textContent).toContain('2 patterns among the 3 loaded rows');
  });

  it('says when nothing is loaded', async () => {
    await render();
    expect(el.querySelector('[data-testid=similar-summary]')?.textContent).toContain('No rows are loaded');
  });
});
