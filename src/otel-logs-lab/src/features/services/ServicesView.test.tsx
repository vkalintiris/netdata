// @vitest-environment jsdom
// Services at a glance with the stats coordinator and the fake plugin in-process: one timeline by the
// service name, its total against the truth, sorting, searching, a row into the logs, a row expanded to its
// chart by level; and, with a scripted answer, hundreds of services drawn virtually and services beyond the
// 200 the plugin lists.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { StatsAnswer, StatsRequest } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS, type Scenario } from '../../fake/headers';
import { handle, statsToWire, truth } from '../../fake/plugin';
import { StatsProvider } from '../../state/stats';
import { addressStore } from '../../state/store';
import { ERRORS, SERVICE_KEY } from './model';
import { ServicesView } from './ServicesView';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
vi.setConfig({ testTimeout: 60_000, hookTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const days = (n: number) => `${NOW_S - n * 86400}-${NOW_S + 1}`;

const calls: StatsRequest[] = [];
/** A scripted answer instead of the fake, for shapes the fake does not make. */
let scripted: ((r: StatsRequest) => StatsAnswer) | null = null;
/** Continuations wait until aborted: a count that stays in progress. */
let hangContinuations = false;

const sizes = { clientHeight: 560, clientWidth: 1000 };
const saved = new Map<string, PropertyDescriptor | undefined>();

beforeAll(() => {
  // The DOM emulation has no layout; the virtual rows measure their box through these.
  for (const [k, v] of Object.entries(sizes)) {
    saved.set(k, Object.getOwnPropertyDescriptor(HTMLElement.prototype, k));
    Object.defineProperty(HTMLElement.prototype, k, { configurable: true, get: () => v });
  }
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      if (body.op === 'stats') calls.push(body);
      await new Promise((r) => setTimeout(r, 1));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      if (hangContinuations && body.next)
        await new Promise((_, reject) => init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError'))));
      if (scripted && body.op === 'stats') return new Response(JSON.stringify(statsToWire(scripted(body))), { status: 200 });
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

async function open(params: Record<string, string>) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), main: 'services', ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: params.fake ?? 'default' }), cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <TooltipProvider>
        <PartsEnvProvider env={env}>
          <StatsProvider>
            <ServicesView />
          </StatsProvider>
        </PartsEnvProvider>
      </TooltipProvider>,
    ),
  );
}

afterEach(async () => {
  scripted = null;
  hangContinuations = false;
  await act(async () => root?.unmount());
  el.remove();
  calls.length = 0;
});

const q = (id: string, from: ParentNode = el) => from.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;
const all = (id: string, from: ParentNode = el) => [...from.querySelectorAll(`[data-testid="${id}"]`)] as HTMLElement[];
const text = (id: string) => q(id)?.textContent ?? '';
const finished = (e: HTMLElement | null) => ['complete', 'incomplete'].includes(e?.dataset.state ?? '');
const names = () => all('service-row').map((r) => r.dataset.name);
const errorsCounting = () => q('services')?.dataset.errorsState === 'counting';
const errorsFinished = () => ['complete', 'incomplete'].includes(q('services')?.dataset.errorsState ?? '');
const cellNumber = (row: HTMLElement, id: string) => Number((q(id, row)!.textContent ?? '').replace(/[^\d.]/g, ''));

async function until(cond: () => boolean, what: string, ms = 30_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

describe('services at a glance', () => {
  it('asks one timeline by the service name and one under "level is at least error"; rows add up to the truth', async () => {
    await open({ range: days(3), zone: 'utc' });
    await until(() => finished(q('services')) && errorsFinished(), 'the counts');
    const first = calls.filter((c) => c.next === undefined);
    expect(first).toHaveLength(2);
    const [records, errors] = [first.find((c) => c.query.where.length === 0)!, first.find((c) => c.query.where.length === 1)!];
    expect(records.timeline).toEqual({ step: 3600, origin: 0, by: SERVICE_KEY });
    expect(records.values).toBeUndefined();
    expect(errors.timeline).toEqual(records.timeline);
    expect(errors.query.where).toEqual(ERRORS);

    const t = truth({ scenario: 'default', seed: 1, nowMs: NOW }, records as never);
    const sum = t.timeline!.buckets.reduce((s, b) => s + b.count, 0);
    expect(text('services-total')).toBe(sum.toLocaleString('en-US'));
    const te = truth({ scenario: 'default', seed: 1, nowMs: NOW }, errors as never);
    const errorSum = te.timeline!.buckets.reduce((s, b) => s + b.count, 0);
    expect(errorSum).toBeGreaterThan(0);
    expect(text('services-errors')).toMatch(new RegExp(`^${errorSum.toLocaleString('en-US')} \\(\\d+(\\.\\d)?% of the matches\\)$`));
    // Each row's errors are its records under the errors condition, its share their ratio.
    const firstRow = all('service-row')[0]!;
    const own = te.timeline!.buckets.reduce((s, b) => s + (b.by?.find(([n]) => n === firstRow.dataset.name)?.[1] ?? 0), 0);
    expect(q('service-errors', firstRow)!.textContent).toBe(own.toLocaleString('en-US'));
    expect(text('services-count')).toMatch(/^36 services \(one of them: records without a service name\)$/);
    expect(text('services-line')).toBe('Records:counted all 3 days');
    expect(text('services-errors-line')).toBe('Errors:counted all 3 days');
    // The errors line does not repeat the issues the records line says.
    expect(q('services-errors-line-issues')).toBeNull();
    expect(text('services-line-issues')).toMatch(/could not be read/);
    expect(q('services-unlisted')).toBeNull();
    // Largest first; rows drawn virtually, so only the first few exist.
    const shown = all('service-row');
    expect(shown.length).toBeGreaterThan(5);
    const counts = shown.map((r) => Number(r.querySelectorAll('[role=cell]')[2]!.textContent!.replace(/,/g, '')));
    expect(counts).toEqual([...counts].sort((a, b) => b - a));
  });

  it('sorts by name, searches, and leads a row into the logs as one history step', async () => {
    await open({ range: days(3), w: 'in,level,error' });
    await until(() => finished(q('services')), 'the count');
    await act(async () => q('sort-name')!.click());
    const sorted = names();
    expect(sorted.slice(0, 3)).toEqual([...sorted.slice(0, 3)].sort((a, b) => a!.toLowerCase().localeCompare(b!.toLowerCase())));
    expect(addressStore().get().address).toMatchObject({ ss: 'name', sd: 'asc' });

    const search = q('services-search') as HTMLInputElement;
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      set.call(search, 'no serv');
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(names()).toEqual(['']);
    expect(addressStore().get().address.sq).toBe('no serv');

    const steps = window.history.length;
    await act(async () => q('service-logs')!.click());
    const a = addressStore().get().address;
    expect(a.main).toBe('logs');
    expect(a.w).toEqual([
      { key: 'level', op: 'in', values: ['error'] },
      { key: SERVICE_KEY, op: 'in', values: [null] },
    ]);
    expect(window.history.length).toBe(steps + 1);
  });

  it('says the numbers are still counting until both counts end', async () => {
    // The first part covers the newest hour; its continuation never answers.
    scripted = (r) => ({
      timeline: {
        step: r.timeline!.step,
        origin: r.timeline!.origin,
        by: SERVICE_KEY,
        buckets: [{ start: r.query.before - 3600, end: r.query.before, count: 10, by: [['cart', 6], ['pay', 4]] }],
      },
      status: { complete: false, covered: { after: r.query.before - 3600, before: r.query.before }, remaining: { files: 1, bytes: 0 }, took_ms: 0, settled_before: 0, searched: [], issues: [], next: { v: 1 } },
    });
    hangContinuations = true;
    await open({ range: days(1) });
    await until(() => all('service-row').length === 2 && errorsCounting(), 'the first parts');
    const row = all('service-row')[0]!;
    expect(q('service-records', row)!.textContent).toBe('6+');
    expect(q('service-errors', row)!.textContent).toBe('6+');
    expect(q('service-error-share', row)!.textContent).toBe('≈100%');
    expect(text('services-errors')).toMatch(/^10\+/);
  });

  it('sorts by errors and by error share', async () => {
    await open({ range: days(3) });
    await until(() => finished(q('services')) && errorsFinished(), 'the counts');
    expect(q('service-records', all('service-row')[0]!)!.textContent).not.toMatch(/\+$/);
    await act(async () => q('sort-errors')!.click());
    const errors = all('service-row').map((r) => cellNumber(r, 'service-errors'));
    expect(errors).toEqual([...errors].sort((a, b) => b - a));
    expect(q('sort-errors')!.closest('[role=columnheader]')!.getAttribute('aria-sort')).toBe('descending');
    await act(async () => q('sort-error-share')!.click());
    const shares = all('service-row').map((r) => cellNumber(r, 'service-error-share'));
    expect(shares).toEqual([...shares].sort((a, b) => b - a));
    await act(async () => q('sort-error-share')!.click());
    const up = all('service-row').map((r) => cellNumber(r, 'service-error-share'));
    expect(up).toEqual([...up].sort((a, b) => a - b));
    // Both error orders are in the address, so a reload and a copied link keep them.
    const sp = new URLSearchParams(location.search);
    expect([sp.get('ss'), sp.get('sd')]).toEqual(['errorShare', 'asc']);
  });

  it('reads an error order from the address', async () => {
    await open({ range: days(3), ss: 'errors', sd: 'desc' });
    await until(() => finished(q('services')) && errorsFinished(), 'the counts');
    const errors = all('service-row').map((r) => cellNumber(r, 'service-errors'));
    expect(errors).toEqual([...errors].sort((a, b) => b - a));
    expect(q('sort-errors')!.closest('[role=columnheader]')!.getAttribute('aria-sort')).toBe('descending');
  });

  it('reads its sort, search and expanded rows from the address', async () => {
    await open({ range: days(1), ss: 'name', sd: 'desc', sq: 'a', sx: '!0' });
    await until(() => finished(q('services')), 'the count');
    const shown = names();
    expect(shown.every((n) => n === '' || n!.toLowerCase().includes('a'))).toBe(true);
    expect(shown.filter((n) => n !== '')).toEqual([...shown.filter((n) => n !== '')].sort((a, b) => b!.toLowerCase().localeCompare(a!.toLowerCase())));
    expect((q('services-search') as HTMLInputElement).value).toBe('a');
    const noName = all('service-row').find((r) => r.dataset.name === '')!;
    expect(q('service-expand', noName)!.getAttribute('aria-expanded')).toBe('true');
    // Folding writes the address too.
    await act(async () => q('service-expand', noName)!.click());
    expect(addressStore().get().address.sx).toEqual([]);
  });

  it('expands a row to its chart by level, asked with the service as an added condition', async () => {
    await open({ range: days(1) });
    await until(() => finished(q('services')), 'the count');
    const row = all('service-row')[0]!;
    const name = row.dataset.name!;
    const before = calls.length;
    await act(async () => q('service-expand', row)!.click());
    await until(() => finished(q('service-expanded-line')), 'the chart by level');
    const asked = calls.slice(before).filter((c) => c.next === undefined);
    expect(asked).toHaveLength(1);
    expect(asked[0]!.timeline?.by).toBe('level');
    expect(asked[0]!.query.where).toEqual([{ key: SERVICE_KEY, op: 'in', values: [name] }]);
    const rowCount = Number(row.querySelectorAll('[role=cell]')[2]!.textContent!.replace(/,/g, ''));
    const levels = all('service-level').reduce((s, e) => s + Number(e.textContent!.replace(/[^\d]/g, '')), 0);
    expect(levels).toBe(rowCount);
  });

  it('draws hundreds of services virtually and says when more services exist than are listed', async () => {
    scripted = (r) => {
      const by: [string, number][] = Array.from({ length: 200 }, (_, i) => [`svc-${String(i).padStart(3, '0')}`, 1 + i]);
      const listed = by.reduce((s, [, n]) => s + n, 0);
      return {
        timeline: { step: r.timeline!.step, origin: r.timeline!.origin, by: SERVICE_KEY, buckets: [{ start: r.query.after, end: r.query.after + r.timeline!.step, count: listed + 50, by }] },
        status: { complete: true, covered: { after: r.query.after, before: r.query.before }, remaining: { files: 0, bytes: 0 }, took_ms: 0, settled_before: 0, searched: [], issues: [] },
      };
    };
    await open({ range: days(1) });
    await until(() => finished(q('services')), 'the count');
    expect(text('services-count')).toBe('200 services');
    expect(all('service-row').length).toBeLessThan(60);
    expect(text('services-unlisted')).toMatch(/in each part of the count, the services not among the 200 with the most records are counted together\. 50 records belong to them/);
    expect(text('services-unlisted')).not.toMatch(/per bar/);
  });
});
