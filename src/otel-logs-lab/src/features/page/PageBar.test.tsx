// @vitest-environment jsdom
// The page's part of the bar in a DOM emulation, with the fake plugin answering in-process through the page's
// client. Stand-ins for the query and list regions give the keyboard something to move the focus to.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { Seconds } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS } from '../../fake/headers';
import { handle } from '../../fake/plugin';
import { decodeAddress, encodeAddress, defaults, type Address } from '../../state/address';
import { FieldNamesProvider } from '../../state/fieldnames';
import { StatsProvider } from '../../state/stats';
import { addressStore } from '../../state/store';
import { connectionMonitor } from './connection';
import { retryEverything } from './ConnectionBanner';
import { densityStore } from './density';
import { PageBar } from './PageBar';
import { SAVED_KEY } from './saved';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S: Seconds = Math.floor(NOW / 1000);

/** The node has never received logs: every answer is empty. */
let emptyNode = false;
const calls: Record<string, unknown>[] = [];

function emptyAnswer(body: Record<string, unknown>): string {
  const q = (body.query ?? body) as { after: number; before: number };
  const status = { complete: true, covered: { after: q.after, before: q.before }, settled_before: NOW_S - 86400 };
  if (body.op === 'fields') return JSON.stringify({ fields: [], services: 0, matched: 0, truncated: false, status });
  const values = ((body.values as { key: string }[] | undefined) ?? []).map((v) => ({ key: v.key, countable: true, matches: 0, null: 0, values: [], truncated: false }));
  return JSON.stringify({ values, status });
}

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      calls.push(body);
      await new Promise((r) => setTimeout(r, 2));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      if (emptyNode) return new Response(emptyAnswer(body), { status: 200 });
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'small') as 'small', seed: 1, nowMs: NOW });
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

const clipboard = { writeText: vi.fn(async (_t: string) => {}) };
Object.defineProperty(navigator, 'clipboard', { value: clipboard, configurable: true });

let root: Root | null = null;
let el: HTMLElement;

function setAddress(a: Partial<Address>) {
  window.history.replaceState(null, '', `/${encodeAddress({ ...defaults(), fake: 'small', fakenow: String(NOW), ...a })}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

async function mount(a: Partial<Address> = {}) {
  setAddress(a);
  addressStore();
  el = document.createElement('div');
  document.body.appendChild(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: 'small' }), cache: new SettledCache() };
  await act(async () => {
    root!.render(
      <TooltipProvider>
        <PartsEnvProvider env={env}>
          <StatsProvider>
            <FieldNamesProvider>
              <header>
                <div data-slot="bar">
                  <button type="button">Last 1 hour</button>
                  <PageBar />
                </div>
              </header>
              <div data-slot="query">
                <input data-testid="query-text" aria-label="Free text" />
              </div>
              <div data-slot="list">
                <div role="listbox" tabIndex={0} aria-label="Log records" />
              </div>
            </FieldNamesProvider>
          </StatsProvider>
        </PartsEnvProvider>
      </TooltipProvider>,
    );
  });
}

beforeEach(() => {
  calls.length = 0;
  emptyNode = false;
  localStorage.clear();
  clipboard.writeText.mockClear();
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  el?.remove();
  document.body.innerHTML = '';
});

const q = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const byText = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === text)!;

async function until(cond: () => boolean, what: string, ms = 5000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

async function key(k: string, target: Element = document.activeElement ?? document.body) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
  });
}

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    set.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('copy link', () => {
  it('copies the exact view (absolute range, the list anchor) and confirms it; `y` does the same', async () => {
    await mount({ range: { kind: 'relative', seconds: 900 }, anchor: 'row-1', q: 'timeout' });
    await act(async () => byText('Copy link').click());
    await until(() => q('copy-link-done') !== null, 'the confirmation');
    const url = new URL(clipboard.writeText.mock.calls[0]![0]);
    const { address } = decodeAddress(url.search);
    expect(address.range).toEqual({ kind: 'absolute', after: NOW_S + 1 - 900, before: NOW_S + 1 });
    expect([address.anchor, address.q]).toEqual(['row-1', 'timeout']);
    expect(q('copy-link-done')!.textContent).toContain('the range is fixed');

    await key('y', document.body);
    await until(() => clipboard.writeText.mock.calls.length === 2, 'the second copy');
    expect(clipboard.writeText.mock.calls[1]![0]).toBe(clipboard.writeText.mock.calls[0]![0]);
  });

  it('shows the link to copy by hand when the browser refuses', async () => {
    clipboard.writeText.mockRejectedValueOnce(new Error('denied'));
    await mount();
    await act(async () => byText('Copy link').click());
    await until(() => q('copy-link-url') !== null, 'the link');
    expect((q('copy-link-url') as HTMLInputElement).value).toContain('range=');
  });
});

describe('saved searches', () => {
  it('saves from the keyboard, survives a new page, opens as one history step, renames and deletes', async () => {
    await mount({ w: [{ key: 'level', op: 'gte', value: 'warn' }], q: 'timeout' });
    await key('s', document.body);
    const name = q('saved-name') as HTMLInputElement;
    expect(document.activeElement).toBe(name);
    expect(name.value).toBe('level gte warn, "timeout"');
    await type(name, 'Warnings with timeout');
    await act(async () => name.form!.requestSubmit());
    expect(q('saved-notice')!.textContent).toContain('Saved “Warnings with timeout”');
    expect(JSON.parse(localStorage.getItem(SAVED_KEY)!).items[0]).toMatchObject({ name: 'Warnings with timeout', withRange: false });

    // Another question, then open the saved one: one history step.
    await act(async () => addressStore().set('query', { w: [], q: 'other' }));
    const steps = window.history.length;
    const item = document.querySelector<HTMLButtonElement>('[data-saved-open]')!;
    await act(async () => item.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'gte', value: 'warn' }]);
    expect(addressStore().get().address.q).toBe('timeout');
    expect(addressStore().get().address.fakenow).toBe(String(NOW));
    expect(window.history.length).toBe(steps + 1);
    expect(q('saved-panel')).toBeNull();

    // Rename with F2, then delete with Delete, then undo.
    await key('s', document.body);
    const open = document.querySelector<HTMLButtonElement>('[data-saved-open]')!;
    open.focus();
    await key('F2', open);
    const rename = document.querySelector<HTMLInputElement>('input[aria-label^="New name"]')!;
    await type(rename, 'Warn+');
    await key('Enter', rename);
    expect(document.querySelector('[data-saved-open]')!.textContent).toContain('Warn+');
    const again = document.querySelector<HTMLButtonElement>('[data-saved-open]')!;
    await key('Delete', again);
    expect(document.querySelector('[data-saved-open]')).toBeNull();
    expect(JSON.parse(localStorage.getItem(SAVED_KEY)!).items).toEqual([]);
    await act(async () => byText('Undo').click());
    expect(JSON.parse(localStorage.getItem(SAVED_KEY)!).items.map((i: { name: string }) => i.name)).toEqual(['Warn+']);
  });
});

describe('the keyboard', () => {
  it('moves the focus between regions and to the free text, and never while typing', async () => {
    await mount();
    await key('l', document.body);
    expect(document.activeElement?.getAttribute('role')).toBe('listbox');
    await key('/');
    expect(document.activeElement).toBe(q('query-text'));
    await key('l');
    expect(document.activeElement).toBe(q('query-text'));
    await key('b', document.body);
    expect(document.activeElement?.textContent).toBe('Last 1 hour');
    await key('r', document.body);
    await until(() => q('page-announce')!.textContent === 'No record is open.', 'the announcement');
  });

  it('shows the shortcut sheet under ? and closes it with ? again', async () => {
    await mount();
    await key('?', document.body);
    expect(q('shortcut-sheet')!.textContent).toContain('Go to the list');
    expect(q('shortcut-sheet')!.textContent).toContain('Previous or next record');
    expect(q('shortcut-clashes')).toBeNull();
    await key('?', q('shortcut-sheet')!);
    await until(() => q('shortcut-sheet') === null, 'the sheet to close');
  });

  it('keeps the density in this browser', async () => {
    await mount();
    expect(densityStore().get()).toBe('comfortable');
    await act(async () => q('density')!.click());
    expect([densityStore().get(), localStorage.getItem('otel-logs-lab.density'), document.documentElement.dataset.density]).toEqual(['compact', 'compact', 'compact']);
    await act(async () => q('density')!.click());
  });
});

describe('the connection', () => {
  it('shows one message for the page and clears it when an answer arrives', async () => {
    await mount();
    await act(async () => connectionMonitor().report({ op: 'rows', failure: { kind: 'unauthorized', status: 401, token: 'missing' } }));
    await act(async () => connectionMonitor().report({ op: 'stats', failure: { kind: 'unauthorized', status: 401, token: 'missing' } }));
    expect(document.querySelectorAll('[data-testid="connection"]')).toHaveLength(1);
    expect(q('connection')!.textContent).toContain('no token is configured');
    expect(q('connection')!.textContent).toContain('(2 calls)');
    await act(async () => connectionMonitor().report({ op: 'stats', failure: null }));
    expect(q('connection')).toBeNull();
  });

  it('retry asks everything again: a relative range anew, else a reload', () => {
    setAddress({ range: { kind: 'absolute', after: 10, before: 20 } });
    const reload = vi.fn();
    expect(retryEverything(reload)).toBe('reloaded');
    expect(reload).toHaveBeenCalledOnce();
  });
});

describe('empty answers', () => {
  it('the conditions matched nothing: says so, and removes the last condition', async () => {
    await mount({ w: [{ key: 'level', op: 'gte', value: 'warn' }, { key: 'resource.attributes.service.name', op: 'in', values: ['no-such-service'] }] });
    await until(() => q('empty-state') !== null, 'the explanation');
    expect(q('empty-state')!.dataset.kind).toBe('no-match');
    expect(calls.filter((c) => c.op === 'fields')).toHaveLength(1);
    await act(async () => q('empty-remove-last')!.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'gte', value: 'warn' }]);
    await until(() => q('empty-state') === null, 'the explanation to go');
  });

  it('no logs in a range of the past, the node has logs at other times', async () => {
    await mount({ range: { kind: 'absolute', after: NOW_S - 400 * 86400, before: NOW_S - 399 * 86400 } });
    await until(() => q('empty-state')?.dataset.kind === 'no-logs' && calls.some((c) => c.op === 'fields'), 'the explanation');
    expect(q('empty-widen')!.textContent).toBe('Widen the range to 7d');
  });

  it('never received: says how to send logs', async () => {
    emptyNode = true;
    await mount();
    await until(() => q('empty-never') !== null, 'the explanation');
    expect(q('empty-never')!.textContent).toContain('OTEL_EXPORTER_OTLP_ENDPOINT');
    const probe = calls.find((c) => c.op === 'fields')!;
    expect(probe).toMatchObject({ after: 1, limit: 1 });
  });

  it('says nothing while something matches', async () => {
    await mount();
    await until(() => calls.some((c) => c.op === 'stats'), 'the statistics');
    await act(async () => new Promise((r) => setTimeout(r, 100)));
    expect(q('empty-state')).toBeNull();
    expect(calls.filter((c) => c.op === 'fields')).toHaveLength(0);
  });
});
