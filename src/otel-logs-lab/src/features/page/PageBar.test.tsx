// @vitest-environment jsdom
// The page's tools and notices in a DOM emulation, with the fake plugin answering in-process through the
// page's client. Stand-ins for the frame's regions give the keyboard somewhere to move the focus.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { callOutcomes } from '../../api/calls';
import { configureClient, transportWith } from '../../api/client';
import { rowsSpec, SettledCache } from '../../api/parts';
import { PartsEnvProvider, useParts } from '../../api/useParts';
import { usePublishOutcome } from '../../state/outcome';
import { useQuery } from '../../state/query';
import type { Seconds } from '../../api/wire';
import { LiveRegion } from '../../components/LiveRegion';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS, type Scenario } from '../../fake/headers';
import { handle } from '../../fake/plugin';
import { decodeAddress, encodeAddress, defaults, type Address } from '../../state/address';
import { FieldNamesProvider } from '../../state/fieldnames';
import { StatsProvider } from '../../state/stats';
import { addressStore, useAddressParam } from '../../state/store';
import { densityStore } from './density';
import { registerShortcut } from '../../state/keys';
import { PageNotices, PageTools } from './PageBar';
import { SAVED_KEY } from './saved';
import { openDialog } from './ui';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S: Seconds = Math.floor(NOW / 1000);

const calls: Record<string, unknown>[] = [];
/** When set, answers to this operation are HTML, as from something in front of the agent. */
let htmlFor: string | null = null;

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      calls.push(body);
      await new Promise((r) => setTimeout(r, 2));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      if (htmlFor === body.op) return new Response('<html>login</html>', { status: 200, headers: { 'content-type': 'text/html' } });
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'small') as Scenario, seed: 1, nowMs: NOW });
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

/** The list's part as far as the page sees it: one `rows` question that publishes its outcome. */
function ListStandIn() {
  const query = useQuery();
  const view = useParts(rowsSpec, { op: 'rows', query, limit: 50, direction: 'backward' });
  usePublishOutcome('list', query, view);
  return null;
}

/** The list's region while the logs are shown, the services' region instead, as the frame swaps them. */
function MainStandIn() {
  const main = useAddressParam('main');
  return main === 'logs' ? (
    <div key="list" data-region="list" tabIndex={-1}>
      <div role="listbox" tabIndex={0} aria-label="Log records" />
    </div>
  ) : (
    <div key="services" data-region="services" tabIndex={-1} />
  );
}

async function mount(a: Partial<Address> = {}, scenario: Scenario = 'small', withList = false, swapping = false) {
  setAddress(a);
  addressStore();
  el = document.createElement('div');
  document.body.appendChild(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: scenario }), cache: new SettledCache() };
  await act(async () => {
    root!.render(
      <TooltipProvider>
        <PartsEnvProvider env={env}>
          <StatsProvider>
            <FieldNamesProvider>
              <header>
                <div data-region="bar" tabIndex={-1}>
                  <button type="button">Last 1 hour</button>
                </div>
                <div data-slot="tools">
                  <PageTools />
                </div>
              </header>
              <div data-region="query" tabIndex={-1}>
                <input role="combobox" aria-label="Add a condition" />
                <input data-testid="query-text" aria-label="Free text" />
              </div>
              <div data-region="notice" tabIndex={-1}>
                <PageNotices />
              </div>
              {swapping ? (
                <MainStandIn />
              ) : (
                <div data-region="list" tabIndex={-1}>
                  <div role="listbox" tabIndex={0} aria-label="Log records" />
                </div>
              )}
              {withList ? <ListStandIn /> : null}
              <LiveRegion />
            </FieldNamesProvider>
          </StatsProvider>
        </PartsEnvProvider>
      </TooltipProvider>,
    );
  });
}

beforeEach(() => {
  calls.length = 0;
  htmlFor = null;
  localStorage.clear();
  clipboard.writeText.mockClear();
  callOutcomes().reset();
  openDialog(null);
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
  it('copies the exact view (absolute range, the list anchor) and confirms it in a toast; `y` does the same', async () => {
    await mount({ range: { kind: 'relative', seconds: 900 }, anchor: 'row-1', q: 'timeout' });
    await act(async () => q('copy-link-button')!.click());
    await until(() => q('toasts')!.textContent!.includes('Link copied'), 'the confirmation');
    // Also where the eyes are: the button says so for a moment, in the same width.
    expect(q('copy-link-button')!.textContent).toBe('Copied ✓');
    const url = new URL(clipboard.writeText.mock.calls[0]![0]);
    const { address } = decodeAddress(url.search);
    expect(address.range).toEqual({ kind: 'absolute', after: NOW_S + 1 - 900, before: NOW_S + 1 });
    expect([address.anchor, address.q]).toEqual(['row-1', 'timeout']);

    await key('y', document.body);
    await until(() => clipboard.writeText.mock.calls.length === 2, 'the second copy');
    expect(clipboard.writeText.mock.calls[1]![0]).toBe(clipboard.writeText.mock.calls[0]![0]);
  });

  it('offers the link to copy by hand when the browser refuses', async () => {
    clipboard.writeText.mockRejectedValueOnce(new Error('denied'));
    await mount();
    await act(async () => q('copy-link-button')!.click());
    await until(() => q('copy-link-url') !== null, 'the link');
    expect((q('copy-link-url') as HTMLInputElement).value).toContain('range=');
  });
});

describe('saved searches', () => {
  it('saves from the keyboard under the chips’ words, opens as one history step, renames and deletes', async () => {
    await mount({ w: [{ key: 'level', op: 'gte', value: 'warn' }, { key: 'resource.attributes.service.name', op: 'in', values: ['frontend'] }], q: 'timeout' });
    await key('s', document.body);
    const name = q('saved-name') as HTMLInputElement;
    expect(document.activeElement).toBe(name);
    expect(name.value).toBe('level is at least warn, service.name is frontend, "timeout"');
    await type(name, 'Warnings with timeout');
    await act(async () => name.form!.requestSubmit());
    expect(q('saved-notice')!.textContent).toContain('Saved “Warnings with timeout”');
    expect(JSON.parse(localStorage.getItem(SAVED_KEY)!).items[0]).toMatchObject({ name: 'Warnings with timeout', withRange: false });
    expect(q('saved-trigger')!.textContent).toBe('Saved (1)');

    // Another question, then open the saved one: one history step.
    await act(async () => addressStore().set('query', { w: [], q: 'other' }));
    const steps = window.history.length;
    await act(async () => document.querySelector<HTMLButtonElement>('[data-saved-open]')!.click());
    expect(addressStore().get().address.q).toBe('timeout');
    expect(addressStore().get().address.w).toHaveLength(2);
    expect(addressStore().get().address.fakenow).toBe(String(NOW));
    expect(window.history.length).toBe(steps + 1);
    expect(q('saved-panel')).toBeNull();

    // Rename with F2; Escape while renaming ends the renaming, not the dialog; then delete and undo.
    await key('s', document.body);
    let open = document.querySelector<HTMLButtonElement>('[data-saved-open]')!;
    open.focus();
    await key('F2', open);
    await key('Escape', document.querySelector('input[aria-label^="New name"]')!);
    expect(q('saved-panel')).not.toBeNull();
    expect(document.querySelector('input[aria-label^="New name"]')).toBeNull();
    open = document.querySelector<HTMLButtonElement>('[data-saved-open]')!;
    await key('F2', open);
    const rename = document.querySelector<HTMLInputElement>('input[aria-label^="New name"]')!;
    await type(rename, 'Warn+');
    await key('Enter', rename);
    expect(document.querySelector('[data-saved-open]')!.textContent).toContain('Warn+');
    await key('Delete', document.querySelector<HTMLButtonElement>('[data-saved-open]')!);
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
    await key('q', document.body);
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Add a condition');
    // Typed after `q`, letters go into the box: no page shortcut fires.
    await key('l');
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Add a condition');
    await key('b', document.body);
    expect(document.activeElement?.getAttribute('data-region')).toBe('bar');
    await key('r', document.body);
    await until(() => q('live-region')!.textContent!.startsWith('No record is open.'), 'the announcement');
  });

  it('switches the view with `v`', async () => {
    await mount();
    await key('v', document.body);
    expect(addressStore().get().address.main).toBe('services');
    await key('v', document.body);
    expect(addressStore().get().address.main).toBe('logs');
  });

  it('gives the focus to the view it shows when `v` takes away the region that had it', async () => {
    await mount({}, 'small', false, true);
    const list = () => document.querySelector<HTMLElement>('[role="listbox"]');
    await act(async () => list()!.focus());
    await key('v');
    expect(addressStore().get().address.main).toBe('services');
    await until(() => document.activeElement?.getAttribute('data-region') === 'services', 'the focus on the services', 2000);
    await key('v');
    await until(() => document.activeElement === list(), 'the focus on the list', 2000);
  });

  it('shows the shortcut sheet under ? from the shared registry, and closes it with ? again', async () => {
    // A feature's keys, registered while it is on the page, as the record panel does.
    const off = registerShortcut({ keys: ['ArrowUp', 'ArrowDown'], label: 'Previous or next record', scope: 'record' });
    await mount();
    await key('?', document.body);
    expect(q('shortcut-sheet')!.textContent).toContain('Go to the list');
    expect(q('shortcut-sheet')!.textContent).toContain('↑↓Previous or next record');
    expect(q('shortcut-sheet')!.textContent).toContain('Rename the saved search');
    off();
    expect(q('shortcut-clashes')).toBeNull();
    await key('?', q('shortcut-sheet')!);
    await until(() => q('shortcut-sheet') === null, 'the sheet to close');
  });

  it('keeps the density in this browser and shows when it is on', async () => {
    await mount();
    expect(densityStore().get()).toBe('comfortable');
    await act(async () => q('density')!.click());
    expect([densityStore().get(), localStorage.getItem('otel-logs-lab.density'), document.documentElement.dataset.density]).toEqual(['compact', 'compact', 'compact']);
    expect(q('density')!.getAttribute('aria-pressed')).toBe('true');
    expect(q('density')!.textContent).toBe('✓ Compact');
    await act(async () => q('density')!.click());
  });
});

describe('the connection', () => {
  it('shows one line for the page and clears it when an answer arrives', async () => {
    await mount();
    // The page's own first answers come first, so that they do not clear the troubles reported below.
    await until(() => calls.some((c) => c.op === 'stats'), 'the statistics');
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    await act(async () => {
      callOutcomes().report({ op: 'rows', failure: { kind: 'unauthorized', status: 401, token: 'missing' } });
      callOutcomes().report({ op: 'stats', failure: { kind: 'unauthorized', status: 401, token: 'missing' } });
    });
    expect(document.querySelectorAll('[data-testid="connection"]')).toHaveLength(1);
    expect(q('connection')!.textContent).toContain('this page has none');
    expect(q('connection')!.textContent).toContain('2 requests');
    // A refused token is not asked again by itself: the line must not say it is (L3a).
    expect(q('connection')!.textContent).not.toContain('tries again by itself');
    await act(async () => callOutcomes().report({ op: 'stats', failure: null }));
    expect(q('connection')).toBeNull();
  });

  it('an answer that is not JSON: shown while a part fails; Retry everything clears it and the parts answer', async () => {
    htmlFor = 'rows';
    await mount({}, 'small', true);
    await until(() => q('connection')?.dataset.kind === 'not_json', 'the line');
    htmlFor = null;
    await act(async () => q('connection-retry')!.click());
    expect(q('connection')).toBeNull();
    await until(() => calls.filter((c) => c.op === 'rows').length >= 2, 'the retry');
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    expect(q('connection')).toBeNull();
  });

  it('an aborted request (a question that changed) never shows a line', async () => {
    await mount({ range: { kind: 'relative', seconds: 3600 } });
    // Each change aborts the requests in flight.
    for (const s of [7200, 10800, 14400]) await act(async () => addressStore().set('time', { range: { kind: 'relative', seconds: s } }));
    await until(() => calls.length > 3, 'the requests');
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    expect(q('connection')).toBeNull();
    expect(callOutcomes().get()).toEqual({ reach: null, understanding: [] });
  });
});

describe('empty answers', () => {
  it('the conditions matched nothing: says so, and removes the last condition', async () => {
    await mount({ w: [{ key: 'level', op: 'gte', value: 'warn' }, { key: 'attributes.http.route', op: 'in', values: ['/no-such-route'] }] });
    await until(() => q('empty-state') !== null, 'the explanation');
    expect(q('empty-state')!.dataset.kind).toBe('no-match');
    expect(q('empty-remove-last')!.textContent).toBe('Remove “http.route is /no-such-route”');
    await act(async () => q('empty-remove-last')!.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'gte', value: 'warn' }]);
  });

  it('a service with no logs in the range: says so of those services, not that the range holds other logs', async () => {
    await mount({ w: [{ key: 'level', op: 'gte', value: 'warn' }, { key: 'resource.attributes.service.name', op: 'in', values: ['no-such-service'] }] });
    await until(() => q('empty-state') !== null, 'the explanation');
    expect(q('empty-state')!.dataset.kind).toBe('no-service-logs');
    expect(q('empty-state')!.textContent).toMatch(/^The services in the conditions have no logs in this range\./);
    expect(q('empty-remove-last')!.textContent).toBe('Remove “service.name is no-such-service”');
    await act(async () => q('empty-remove-last')!.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'gte', value: 'warn' }]);
    await until(() => q('empty-state') === null, 'the explanation to go');
  });

  it('no logs in a range of the past, the node has logs at other times', async () => {
    await mount({ range: { kind: 'absolute', after: NOW_S - 400 * 86400, before: NOW_S - 399 * 86400 } });
    await until(() => q('empty-newest') !== null, 'the way to the newest logs');
    expect(q('empty-state')!.dataset.kind).toBe('no-logs');
    // The newest record lies after this range: older records may lie before it, so widening stays.
    expect(q('empty-widen')!.textContent).toBe('Widen the range to 7d');
  });

  it('no logs in the last hour of a node whose logs ended weeks ago: goes to the newest, offers no widening', async () => {
    await mount({ fake: 'old', range: { kind: 'relative', seconds: 3600 } }, 'old');
    await until(() => q('empty-newest') !== null, 'the way to the newest logs');
    expect(q('empty-widen')).toBeNull();
    const newest = calls.find((c) => c.op === 'rows' && (c as { limit?: number }).limit === 1);
    expect(newest).toMatchObject({ query: { after: 1, where: [] }, direction: 'backward' });
    // The fake's history ends 35 days before now, at the end of the hour that holds it.
    const endS = (Math.floor(NOW / 3_600_000) + 1) * 3600 - 35 * 86400;
    expect(q('empty-newest')!.textContent).toMatch(/^Go to the newest logs \(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC/);
    await act(async () => q('empty-newest')!.click());
    const r = addressStore().get().address.range;
    expect(r.kind).toBe('absolute');
    if (r.kind !== 'absolute') return;
    expect(r.before - r.after).toBe(3600);
    expect(r.before).toBeLessThanOrEqual(endS + 60);
    expect(r.before).toBeGreaterThan(endS - 3600);
    await until(() => q('empty-state') === null, 'the explanation to go');
  });

  it('a range ending a little after the newest record: widening that reaches it stays offered', async () => {
    const endS = (Math.floor(NOW / 3_600_000) + 1) * 3600 - 35 * 86400;
    await mount({ fake: 'old', range: { kind: 'absolute', after: endS + 600, before: endS + 1500 } }, 'old');
    await until(() => q('empty-newest') !== null, 'the way to the newest logs');
    expect(q('empty-widen')!.textContent).toBe('Widen the range to 1h');
  });

  it('never received: says how to send logs', async () => {
    await mount({ fake: 'empty' }, 'empty');
    await until(() => q('empty-never') !== null, 'the explanation');
    expect(q('empty-never')!.textContent).toContain('OTEL_EXPORTER_OTLP_ENDPOINT');
    expect(calls.find((c) => c.op === 'rows' && (c as { limit?: number }).limit === 1)).toMatchObject({ query: { after: 1, where: [] } });
  });

  it('says nothing while something matches, and asks no field names', async () => {
    await mount();
    await until(() => calls.some((c) => c.op === 'stats'), 'the statistics');
    await act(async () => new Promise((r) => setTimeout(r, 100)));
    expect(q('empty-state')).toBeNull();
    expect(calls.filter((c) => c.op === 'fields')).toHaveLength(0);
  });
});
