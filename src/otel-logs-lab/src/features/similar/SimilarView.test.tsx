// @vitest-environment jsdom
// The view over the list, with the fake plugin in-process: the list's lines kept when the view opens and
// grouped "among the N lines loaded"; more lines loaded on request, continuing from the last of them, up to
// the list's bound; a view opened from a link walking on its own; a pattern's lines, a line opening the
// record, and "show these lines" as one history step.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { Level, Row, RowsRequest } from '../../api/wire';
import { FAKE_HEADERS, type Scenario } from '../../fake/headers';
import { handle } from '../../fake/plugin';
import { queryOf } from '../../state/query';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { addressStore } from '../../state/store';
import { keepListRows, MAX_SAMPLE, sampleKey } from './sample';
import { SimilarButton } from './SimilarButton';
import { SimilarView } from './SimilarView';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
vi.setConfig({ testTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const HOUR = `${NOW_S - 3600}-${NOW_S + 1}`;
const DAY = `${NOW_S - 86400}-${NOW_S + 1}`;
const T0 = BigInt(NOW_S - 60) * 1_000_000_000n;

function lr(i: number, level: Level, service: string | null, body: string | null, fields: Row['fields'] = []): LoadedRow {
  const t = String(T0 - BigInt(i) * 1_000_000_000n);
  // The fake's form of an id, of a service it does not have: its place holds by time.
  const row: Row = { id: `${t}.9999.${i}`, t, t_source: 'record', resource: 0, scope: 0, level, fields };
  if (body !== null) row.body = body;
  return { row, resource: service === null ? [] : [['service.name', service]], scope: { name: '', version: '', attributes: [] } };
}

const asked: RowsRequest[] = [];
const sizes = { clientHeight: 600, clientWidth: 800 };
const saved = new Map<string, PropertyDescriptor | undefined>();
beforeAll(() => {
  // The DOM emulation has no layout; the virtual lists measure their box through these.
  for (const [k, v] of Object.entries(sizes)) {
    saved.set(k, Object.getOwnPropertyDescriptor(HTMLElement.prototype, k));
    Object.defineProperty(HTMLElement.prototype, k, { configurable: true, get: () => v });
  }
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      if (body.op === 'rows') asked.push(body);
      await new Promise((r) => setTimeout(r, 1));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'default') as Scenario, seed: 1, nowMs: NOW });
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => {
  for (const [k, d] of saved) if (d) Object.defineProperty(HTMLElement.prototype, k, d);
  configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' });
});

let root: Root | null = null;
let el: HTMLElement;

async function open(params: Record<string, string>, kept?: readonly LoadedRow[]) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), range: HOUR, lv: 'similar', ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  const s = addressStore().get();
  if (kept) keepListRows(sampleKey(queryOf(s.address, s.window), s.address.order), kept);
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: 'default' }), cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <PartsEnvProvider env={env}>
        <SimilarView />
      </PartsEnvProvider>,
    ),
  );
  await act(async () => new Promise((r) => setTimeout(r, 0)));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  asked.length = 0;
  keepListRows('none', []);
  act(() => rowsStore().clear());
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;
const text = (id: string) => q(id)?.textContent ?? '';
const texts = (id: string) => [...el.querySelectorAll(`[data-testid="${id}"]`)].map((e) => e.textContent ?? '');
const settled = () => ['complete', 'incomplete'].includes(q('similar-sample')?.dataset.state ?? '');
const click = (id: string, i = 0) => act(async () => (el.querySelectorAll(`[data-testid="${id}"]`)[i] as HTMLElement).click());

async function until(cond: () => boolean, what: string, ms = 30_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}: ${text('similar-title')} / ${text('similar-sample')} / ${JSON.stringify(asked.slice(0, 3))}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

const KEPT = [
  lr(0, 'error', 'cart', 'connection refused to 10.0.0.1:5432'),
  lr(1, 'info', 'cart', 'GET /api/cart 200 in 4ms'),
  lr(2, 'warn', 'pay', 'connection refused to 10.0.0.2:5432'),
  lr(3, 'error', null, 'connection refused to 10.0.0.3:5432'),
  lr(4, 'info', 'cart', null, [['body.note', 'hi']]),
];

describe('SimilarView', () => {
  it('groups the list’s lines kept when it opened, and asks nothing for them', async () => {
    await open({ w: 'in,level,error' }, KEPT);
    expect(text('similar-title')).toBe('Patterns among the 5 lines loaded');
    expect(text('similar-summary')).toBe('3 patterns');
    expect(texts('similar-pattern')).toEqual(['connection refused to <ip>', 'GET /api/cart <num> in <num>ms', 'note=<*>']);
    expect(text('similar-group')).toContain('3 (60% of the lines loaded)');
    expect(text('similar-sample')).toContain('The lines the list had loaded.');
    expect(asked).toHaveLength(0);

    const before = window.location.search;
    await click('similar-pattern');
    expect(texts('similar-row')).toHaveLength(3);
    expect(text('similar-rows')).toContain('3 lines of the 5 lines loaded');
    // Choosing a pattern writes nothing.
    expect(window.location.search).toBe(before);
    await click('similar-row', 1);
    expect(addressStore().get().address.rec).toBe(KEPT[2]!.row.id);
  });

  it('shows a pattern’s lines in the list by a condition on the body, as one history step', async () => {
    await open({ w: 'in,level,error' }, KEPT);
    await click('similar-pattern');
    expect(text('similar-show-words')).toBe(
      'Shows the lines of the range with the condition “body contains connection refused to”: these, and any other line with those words.',
    );
    const steps = window.history.length;
    await click('similar-show');
    const a = addressStore().get().address;
    expect(a.lv).toBeNull();
    expect(a.w).toEqual([
      { key: 'level', op: 'in', values: ['error'] },
      { key: 'body', op: 'contains', value: 'connection refused to' },
    ]);
    expect(window.history.length).toBe(steps + 1);
  });

  it('shows the lines of a map body by a condition on its message leaf', async () => {
    const leaf = (i: number, n: number) => lr(i, 'info', 'feed', null, [['body.id', String(n)], ['body.post.text', `new post number ${n} published`]]);
    await open({ w: 'contains,body.post.text,old' }, [leaf(0, 1), leaf(1, 2)]);
    expect(texts('similar-pattern')).toEqual(['new post number <num> published']);
    await click('similar-pattern');
    expect(text('similar-show-words')).toBe(
      'Shows the lines of the range with the condition “post.text contains new post number”: these, and any other line with those words. It replaces the condition “post.text contains old”.',
    );
    await click('similar-show');
    expect(addressStore().get().address.w).toEqual([{ key: 'body.post.text', op: 'contains', value: 'new post number' }]);
  });

  it('says why a pattern of field names cannot be shown by a condition', async () => {
    await open({ w: 'contains,body,old' }, KEPT);
    await click('similar-pattern', 2);
    expect((q('similar-show') as HTMLButtonElement).disabled).toBe(true);
    expect(text('similar-show-words')).toMatch(/^These records have no message: no condition can pick a pattern of field names\./);
    await click('similar-pattern', 0);
    expect(text('similar-show-words')).toMatch(/It replaces the condition “body contains old”\.$/);
  });

  it('loads more lines from the last of the list’s, in the list’s order', async () => {
    await open({}, KEPT.slice(0, 2));
    await click('similar-more');
    await until(() => settled() && text('similar-title').includes('1,002'), 'more lines');
    const last = { id: KEPT[1]!.row.id };
    expect(asked[0]).toMatchObject({ direction: 'backward', anchor: last });
    // Continuations are the same request plus `next`.
    expect(asked.every((r) => JSON.stringify(r.anchor) === JSON.stringify(last))).toBe(true);
    expect(text('similar-more')).toBe('Load 1,000 more lines');
    // Back and Forward mount the view again: the sample stays as large as it was asked.
    await act(async () => root!.render(<div />));
    await act(async () =>
      root!.render(
        <PartsEnvProvider env={{ transport: transportWith({ [FAKE_HEADERS.scenario]: 'default' }), cache: new SettledCache() }}>
          <SimilarView />
        </PartsEnvProvider>,
      ),
    );
    await until(() => settled() && text('similar-title').includes('1,002'), 'the same sample again');
  });

  it('walks on its own when opened from a link, and stops at the list’s bound', async () => {
    await open({ order: 'oldest', range: DAY });
    await until(() => text('similar-title') === 'Patterns among the 200 lines loaded', 'the first lines');
    expect(asked[0]).toMatchObject({ direction: 'forward', limit: 200 });
    expect(asked[0]!.anchor).toBeUndefined();
    for (let i = 0; i < 5 && q('similar-more'); i++) {
      const before = text('similar-title');
      await click('similar-more');
      await until(() => text('similar-title') !== before && q('similar-sample')?.dataset.state !== 'counting', 'more lines');
    }
    expect(text('similar-title')).toBe(`Patterns among the ${MAX_SAMPLE.toLocaleString('en-US')} lines loaded`);
    expect(q('similar-more')).toBeNull();
    expect(text('similar-sample')).toContain('That is the most the list holds (5,000 lines).');
  });

  it('says when the sample holds every line of the range', async () => {
    await open({ range: `${NOW_S - 600}-${NOW_S + 1}` });
    await until(settled, 'the first lines');
    if (q('similar-more')) await click('similar-more');
    await until(() => text('similar-sample').includes('These are all the lines that match in the range.'), 'the end of the range');
    expect(q('similar-more')).toBeNull();
  });

  it('the tools button keeps the list’s rows and opens the view as a history step; pressed, it closes it', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&range=${HOUR}`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    act(() => rowsStore().publish('list', KEPT));
    el = document.createElement('div');
    document.body.append(el);
    root = createRoot(el);
    await act(async () => root!.render(<SimilarButton />));
    const steps = window.history.length;
    await click('similar-open');
    expect(addressStore().get().address.lv).toBe('similar');
    expect(window.history.length).toBe(steps + 1);
    expect(q('similar-open')!.getAttribute('aria-pressed')).toBe('true');
    // The list unmounts under the view and clears the store; the kept rows are what the view groups.
    act(() => rowsStore().clear());
    await act(async () => root!.render(<SimilarView />));
    await act(async () => new Promise((r) => setTimeout(r, 0)));
    expect(text('similar-title')).toBe('Patterns among the 5 lines loaded');
    expect(asked).toHaveLength(0);
  });

  it('says when nothing matches', async () => {
    await open({ w: 'in,resource.attributes.service.name,nothing-of-that-name' });
    await until(settled, 'the walk');
    expect(text('similar-title')).toBe('Similar lines');
    expect(text('similar-sample')).toContain('No lines match in the range.');
  });
});
