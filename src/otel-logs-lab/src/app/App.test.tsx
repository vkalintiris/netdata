// @vitest-environment jsdom
// The whole page in a DOM emulation, with the fake plugin answering in-process through the page's client:
// the frame and its slots, parts adding up to the truth, a changed question, the address, busy and failures.

import { vi } from 'vitest';

// jsdom has no matchMedia, and libraries of the features (uPlot) call it when imported: stub it first.
vi.hoisted(() => {
  if (typeof window !== 'undefined' && !window.matchMedia)
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
});

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { configureClient } from '../api/client';
import { FAKE_HEADERS, type Scenario } from '../fake/headers';
import { handle, truth, type FailKind } from '../fake/plugin';
import { encodeCondition } from '../state/address';
import { addressStore } from '../state/store';
import type { Condition } from '../api/wire';
import { App } from './App';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// The page's tests wait on real answers; a loaded machine must not turn slow into failed.
vi.setConfig({ testTimeout: 60_000, hookTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const days = (n: number) => `${NOW_S - n * 86400}-${NOW_S + 1}`;

/** When set, continuations wait here until the test opens it: the test, not the timing, orders events. */
let gate: { promise: Promise<void>; open: () => void } | null = null;

function closeGate() {
  let open!: () => void;
  const promise = new Promise<void>((r) => (open = r));
  gate = { promise, open };
}

/** When on, each `stats` continuation waits for the test to release it: one part at a time. */
let holdParts = false;
const held: (() => void)[] = [];

/** Requests seen by the fake, with whether they were aborted. */
const calls: { body: Record<string, unknown>; signal: AbortSignal | null | undefined }[] = [];

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      calls.push({ body, signal: init?.signal });
      if (gate && body.next !== undefined) await gate.promise;
      if (holdParts && body.op === 'stats' && body.next !== undefined) await new Promise<void>((r) => held.push(r));
      const reply = handle(body, {
        scenario: (h.get(FAKE_HEADERS.scenario) ?? 'default') as Scenario,
        seed: Number(h.get(FAKE_HEADERS.seed) ?? 1),
        nowMs: Number(h.get(FAKE_HEADERS.now) ?? NOW),
        ...(h.get(FAKE_HEADERS.fail) ? { fail: h.get(FAKE_HEADERS.fail) as FailKind } : {}),
      });
      // A few milliseconds per call, so that parts arrive one by one.
      await new Promise((r) => setTimeout(r, 2));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      if (reply.drop) throw new TypeError('connection closed');
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

let root: Root | null = null;
let el: HTMLElement;

async function open(params: Record<string, string | string[]>) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), probe: '1' });
  for (const k of Object.keys(params)) sp.delete(k);
  for (const [k, v] of Object.entries(params)) for (const x of Array.isArray(v) ? v : [v]) sp.append(k, x);
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () => root!.render(<App />));
}

afterEach(async () => {
  gate?.open();
  gate = null;
  holdParts = false;
  for (const r of held.splice(0)) r();
  await act(async () => root?.unmount());
  el.remove();
  calls.length = 0;
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;
const stateOf = (id: string) => q(`${id}-state`)?.dataset.state;

async function until(cond: () => boolean, what: string, ms = 30_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

const done = (id: string) => () => stateOf(id) === 'complete' || stateOf(id) === 'incomplete';

describe('the page', () => {
  it('has its regions; the record opens only with rec', async () => {
    await open({ fake: 'small' });
    for (const slot of ['bar', 'query', 'chart', 'fields', 'list']) expect(el.querySelector(`[data-slot="${slot}"]`)).not.toBeNull();
    expect(el.querySelector('[data-slot="record"]')).toBeNull();
  });

  it('adds parts up to the truth, the total only growing', async () => {
    // Parts are released one at a time, so each total is on the page before the next part exists.
    holdParts = true;
    await open({ range: days(3) });
    const totals: number[] = [];
    for (;;) {
      await until(() => held.length > 0 || done('chart')(), 'a part');
      const t = Number(q('chart-probe')!.dataset.total);
      if (t !== totals[totals.length - 1]) totals.push(t);
      if (done('chart')()) break;
      await act(async () => held.shift()!());
    }
    const request = JSON.parse(q('chart-probe')!.dataset.request!);
    const t = truth({ scenario: 'default', seed: 1, nowMs: NOW }, request);
    expect(totals.length).toBeGreaterThan(2);
    for (let i = 1; i < totals.length; i++) expect(totals[i]).toBeGreaterThan(totals[i - 1]!);
    expect(totals[totals.length - 1]).toBe(t.timeline!.buckets.reduce((s, b) => s + b.count, 0));
    await until(() => el.querySelectorAll('[data-testid="row"]').length === 50, 'the list');
  });

  it('aborts a changed question and never shows its answer', async () => {
    // The old question's continuations are held, so the change certainly comes while it is running.
    closeGate();
    await open({ range: days(3) });
    await until(() => (q('chart-probe')?.dataset.total ?? '') !== '', 'a first part');
    const old = q('chart-probe')!.dataset.question;
    await act(async () => addressStore().set('query', { q: 'timeout' }));
    // The new question's continuations may now go on; the held one was aborted.
    gate!.open();
    gate = null;
    await until(() => {
      expect(q('chart-probe')!.dataset.question).not.toBe(old);
      return done('chart')();
    }, 'the new question');
    expect(calls.some((c) => c.body.op === 'stats' && !JSON.stringify(c.body).includes('timeout') && c.signal?.aborted)).toBe(true);
  });

  it('reads conditions with any character from the address, and back restores them', async () => {
    const conditions: Condition[] = [
      { key: 'resource.attributes.service.name', op: 'in', values: ['a,b', 'say "hi"', 'ünï ✓', 'k=v&x', '#h', 'l1\nl2'] },
      { key: 'attributes.user.id', op: 'not_in', values: [null] },
    ];
    await open({ fake: 'small', range: days(1), w: conditions.map(encodeCondition), q: 'a & b #c' });
    const chips = () => [...el.querySelectorAll('[data-chip]')].map((c) => c.getAttribute('data-chip'));
    expect(chips()).toEqual(conditions.map(encodeCondition));
    expect((q('query-text') as HTMLInputElement).value).toBe('a & b #c');
    expect(el.textContent).toContain('is set');
    const before = window.location.search;
    await act(async () => addressStore().set('query', { q: 'next' }));
    expect(window.location.search).toContain('q=next');
    window.history.replaceState(null, '', before);
    await act(async () => window.dispatchEvent(new PopStateEvent('popstate')));
    expect((q('query-text') as HTMLInputElement).value).toBe('a & b #c');
    expect(chips()).toEqual(conditions.map(encodeCondition));
  });

  it('shows an unreadable address as a notice, not a failure', async () => {
    await open({ fake: 'small', range: 'yesterday', w: 'bogus', v: '9' });
    expect(q('address-problems')?.textContent).toContain('newer page');
    await until(done('chart'), 'the chart');
  });

  it('shows busy, then the answer', async () => {
    await open({ fake: 'busy', range: days(1) });
    await until(() => stateOf('chart') === 'busy', 'busy');
    expect(q('chart-state')!.textContent).toContain('busy');
    await until(done('chart'), 'the answer after busy', 20_000);
  }, 30_000);

  const failures: Record<string, RegExp> = {
    '': /answered with an error/,
    unreachable: /cannot be reached/,
    unauthorized: /did not accept the token/,
    timeout: /timed out/,
    not_json: /not JSON/,
    bad_request: /simulated refusal/,
  };
  for (const [fail, message] of Object.entries(failures))
    it(`shows the failure: ${fail || 'continuations fail'}`, async () => {
      await open({ fake: 'failing', range: days(3), ...(fail ? { fail } : {}) });
      const part = fail ? 'list' : 'chart';
      await until(() => stateOf(part) === 'failed', 'the failure');
      expect(q(`${part}-state`)!.textContent).toMatch(message);
      // A failed continuation keeps this question's parts, never another's.
      if (!fail) expect(Number(q('chart-probe')!.dataset.total)).toBeGreaterThan(0);
    });

  it('sends one stats request per question for the chart and the opened fields', async () => {
    await open({ fake: 'small', range: days(1), open: ['resource.attributes.host.name', 'level'] });
    await until(done('chart'), 'the chart');
    await until(() => [...el.querySelectorAll('[data-testid="values-state"]')].every((s) => (s as HTMLElement).dataset.state === 'complete' || (s as HTMLElement).dataset.state === 'incomplete'), 'the fields');
    const firsts = calls.filter((c) => c.body.op === 'stats' && c.body.next === undefined && !c.signal?.aborted);
    expect(firsts).toHaveLength(1);
    expect(firsts[0]!.body).toMatchObject({ timeline: { by: 'level' }, values: [{ key: 'level' }, { key: 'resource.attributes.host.name' }] });
    // A field opened later asks with only its own section.
    await act(async () => addressStore().set('fields', { open: ['resource.attributes.host.name', 'level', 'attributes.http.route'] }));
    await until(() => calls.filter((c) => c.body.op === 'stats' && c.body.next === undefined).length === 2, 'the late field');
    const late = calls.filter((c) => c.body.op === 'stats' && c.body.next === undefined)[1]!.body;
    expect(late.timeline).toBeUndefined();
    expect(late.values).toEqual([{ key: 'attributes.http.route' }]);
  });

  it('switches the main area to services at a glance, and back', async () => {
    await open({ fake: 'small', main: 'services', range: days(1) });
    expect(el.querySelector('[data-slot="services"]')).not.toBeNull();
    expect(el.querySelector('[data-slot="list"]')).toBeNull();
    await until(done('services'), 'the services');
    expect(q('services-probe')!.querySelectorAll('tr').length).toBeGreaterThan(1);
    await act(async () => addressStore().set('frame', { main: 'logs' }));
    expect(el.querySelector('[data-slot="list"]')).not.toBeNull();
  });

  it('shares the loaded rows: their count, and previous and next in the record', async () => {
    await open({ fake: 'small', range: days(1) });
    await until(() => q('loaded-count')?.textContent === ' · 50 loaded rows', 'the loaded rows');
    const ids = [...el.querySelectorAll('[data-testid="row"]')].map((r) => r as HTMLElement);
    await act(async () => ids[1]!.click());
    await until(() => q('record-probe')?.textContent?.includes('"id"') ?? false, 'the record');
    const button = (name: string) => [...el.querySelectorAll('[data-slot="record"] button')].find((b) => b.textContent === name) as HTMLButtonElement;
    expect(button('Previous').disabled).toBe(false);
    await act(async () => button('Previous').click());
    await until(() => button('Previous').disabled, 'the first row');
    expect(new URLSearchParams(window.location.search).get('rec')).toBe(addressStore().get().address.rec);
  });

  it('says a record no longer exists', async () => {
    await open({ fake: 'small', rec: `${BigInt(NOW_S - 90 * 86400) * 1_000_000_000n}.0.0` });
    await until(() => q('record-gone') !== null, 'gone');
  });
});
