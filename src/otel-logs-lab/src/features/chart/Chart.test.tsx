// @vitest-environment jsdom
// The chart with the stats coordinator and the fake plugin in-process: what it asks, its total and line as
// parts arrive, stop and continue, a field breakdown with "not counted", and series that overlap. uPlot
// needs a canvas, which the DOM emulation lacks, so the plot itself is replaced; its logic is tested apart.

import { act, useEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { StatsRequest } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS, type Scenario } from '../../fake/headers';
import { handle, truth } from '../../fake/plugin';
import { FieldNamesProvider } from '../../state/fieldnames';
import { StatsProvider, useStatsCoordinator, type StatsCoordinator } from '../../state/stats';
import { addressStore } from '../../state/store';
import { Chart } from './Chart';

vi.mock('./Plot', () => ({ Plot: () => null }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
vi.setConfig({ testTimeout: 60_000, hookTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const days = (n: number) => `${NOW_S - n * 86400}-${NOW_S + 1}`;

const calls: StatsRequest[] = [];
let holdParts = false;
const held: (() => void)[] = [];

beforeAll(() => {
  // The DOM emulation has no layout: the chart measures 800 px.
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ width: 800, height: 140, x: 0, y: 0, top: 0, left: 0, right: 800, bottom: 140, toJSON: () => ({}) });
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      if (body.op === 'stats') calls.push(body);
      if (holdParts && body.op === 'stats' && body.next !== undefined) await new Promise<void>((r) => held.push(r));
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'default') as Scenario, seed: 1, nowMs: NOW });
      await new Promise((r) => setTimeout(r, 1));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => {
  vi.restoreAllMocks();
  configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' });
});

let root: Root | null = null;
let coordinator: StatsCoordinator | null = null;

function Grab() {
  const c = useStatsCoordinator();
  useEffect(() => {
    coordinator = c;
  }, [c]);
  return null;
}
let el: HTMLElement;

async function open(params: Record<string, string>) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), ...params });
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
            <FieldNamesProvider>
              <Grab />
              <Chart />
            </FieldNamesProvider>
          </StatsProvider>
        </PartsEnvProvider>
      </TooltipProvider>,
    ),
  );
}

afterEach(async () => {
  holdParts = false;
  for (const r of held.splice(0)) r();
  await act(async () => root?.unmount());
  el.remove();
  calls.length = 0;
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement;
const text = (id: string) => q(id)?.textContent ?? '';
const done = () => ['complete', 'incomplete'].includes(q('chart')?.dataset.state ?? '');

async function until(cond: () => boolean, what: string, ms = 30_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

const legend = () =>
  [...el.querySelectorAll('[data-testid="chart-legend"] li')].map((li) => ({
    id: (li as HTMLElement).dataset.series!,
    total: Number(li.querySelector('.text-muted')!.textContent!.replace(/,/g, '')),
  }));

describe('the chart', () => {
  it('asks one timeline by level on a grid for its width, and its total is the truth', async () => {
    await open({ range: days(3), zone: 'utc' });
    await until(done, 'the count');
    const first = calls.find((c) => c.next === undefined)!;
    // 3 days at 800 px: 200 bars allowed, so half-hour buckets.
    expect(first.timeline).toEqual({ step: 1800, origin: 0, by: 'level' });
    const t = truth({ scenario: 'default', seed: 1, nowMs: NOW }, first as never);
    const sum = t.timeline!.buckets.reduce((s, b) => s + b.count, 0);
    expect(text('chart-total')).toBe(sum.toLocaleString('en-US'));
    expect(legend().reduce((s, x) => s + x.total, 0)).toBe(sum);
    expect(text('chart-line')).toBe('counted all 3 days');
    // The fake has failed and remote-only files: incomplete, in words.
    expect(text('chart-issues')).toMatch(/could not be read/);
  });

  it('reads "N in the newest part" while counting, and stops and continues', async () => {
    holdParts = true;
    await open({ range: days(3) });
    await until(() => held.length > 0, 'a first part');
    expect(text('chart-total')).toMatch(/^[\d,]+ in the newest \d+ (\w+ )?of 3 days$/);
    expect(text('chart-line')).toMatch(/^counted the newest .* of 3 days/);
    const stop = [...q('chart-line').querySelectorAll('button')].find((b) => b.textContent === 'Stop')!;
    await act(async () => stop.click());
    await until(() => q('chart-line').dataset.waiting === 'stopped', 'stopped');
    expect(text('chart-line')).toMatch(/^stopped: counted the newest/);
    holdParts = false;
    for (const r of held.splice(0)) r();
    const cont = [...q('chart-line').querySelectorAll('button')].find((b) => b.textContent === 'Continue')!;
    await act(async () => cont.click());
    await until(done, 'the count');
    expect(text('chart-total')).toMatch(/^[\d,]+$/);
  });

  it('by a field: top values, "no value" and "not counted" as series, and a new timeline-only request', async () => {
    await open({ range: days(3) });
    await until(done, 'the count');
    const before = calls.length;
    await act(async () => addressStore().set('chart', { by: 'attributes.user.id' }));
    await until(() => done() && calls.length > before, 'the count by user.id');
    expect(calls.slice(before).every((c) => c.timeline?.by === 'attributes.user.id' && c.values === undefined)).toBe(true);
    const ids = legend().map((x) => x.id);
    expect(ids.filter((id) => id.startsWith('value='))).toHaveLength(8);
    expect(ids.slice(-4)).toEqual(['other', 'none', 'unlisted', 'uncounted']);
    expect(text('chart-issues')).toMatch(/^In the counted range: .*in at least .*could not be counted by user\.id/);
    // The values beyond the 200 listed are a series of their own: the bars stay a partition.
    expect(q('chart-overlap')).toBeNull();
    expect(q('chart-short')).toBeNull();
    const total = Number(q('chart').dataset.total);
    expect(legend().reduce((s, x) => s + x.total, 0)).toBe(total);

    // 16 values instead of 8: "other" shrinks by what the eight more hold.
    const other = legend().find((x) => x.id === 'other')!.total;
    const sixteen = [...el.querySelectorAll('[aria-label="Values shown"] button')].find((b) => b.textContent === '16')!;
    await act(async () => (sixteen as HTMLButtonElement).click());
    expect(legend().filter((x) => x.id.startsWith('value='))).toHaveLength(16);
    expect(legend().find((x) => x.id === 'other')!.total).toBeLessThan(other);
    // The choice is the chart's parameter `byn`, left out of the address at its default.
    expect(addressStore().get().address.byn).toBe('16');
    expect(window.location.search).toContain('byn=16');
    const eight = [...el.querySelectorAll('[aria-label="Values shown"] button')].find((b) => b.textContent === '8')!;
    await act(async () => (eight as HTMLButtonElement).click());
    expect(legend().filter((x) => x.id.startsWith('value='))).toHaveLength(8);
    expect(window.location.search).not.toContain('byn');
  });

  it('over a range that follows the present, holds the place of the live line while counting, and the count line keeps its height', async () => {
    holdParts = true;
    await open({ range: '3d' });
    await until(() => held.length > 0, 'a first part');
    // Counting: the live line is not shown yet, but its place is, so that the record below does not move.
    expect(q('chart-live')).toBeNull();
    expect(q('chart-live-place')).not.toBeNull();
    expect(q('chart-live-place').getAttribute('aria-hidden')).toBe('true');
    // As tall with its Stop button as without it.
    expect(q('chart-line').classList.contains('min-h-[1.125rem]')).toBe(true);
  });

  it('holds the place of the values switch out of sight until it shows, after Table', async () => {
    await open({ range: days(3) });
    await until(done, 'the count');
    const place = () => q('chart-top');
    const table = () => [...el.querySelectorAll('button')].find((b) => b.textContent === 'Table')!;
    const after = (a: Node, b: Node) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
    expect(place()).not.toBeNull();
    expect(place().classList.contains('invisible')).toBe(true);
    expect(place().hasAttribute('inert')).toBe(true);
    expect(after(table(), place())).toBe(true);
    expect(after(place(), q('chart-total'))).toBe(true);
    const before = calls.length;
    await act(async () => addressStore().set('chart', { by: 'attributes.user.id' }));
    await until(() => done() && calls.length > before, 'the count by user.id');
    expect(place().classList.contains('invisible')).toBe(false);
    expect(place().hasAttribute('inert')).toBe(false);
    expect(after(table(), place())).toBe(true);
  });

  it('shows the table with plain digits', async () => {
    await open({ range: days(3), zone: 'utc' });
    await until(done, 'the count');
    const button = [...el.querySelectorAll('button')].find((b) => b.textContent === 'Table')!;
    await act(async () => button.click());
    const table = document.querySelector('[data-testid="chart-table"]')!;
    const counts = [...table.querySelectorAll('tbody tr')].map((tr) => tr.children[2]!.textContent!);
    expect(counts.some((c) => Number(c) >= 1000)).toBe(true);
    expect(counts.every((c) => /^\d*$/.test(c))).toBe(true);
    expect(document.body.textContent).toContain('blank cells: not counted yet');
    // Each row's button says which bar it opens, for a screen reader.
    expect(table.querySelector('tbody tr button')!.getAttribute('aria-label')).toMatch(/^Open the list at \d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC to /);
  });

  it('follows the live head: the slid window, the dropped buckets, and when it was counted', async () => {
    await open({ range: days(1), zone: 'utc' });
    await until(done, 'the count');
    expect(q('chart-live')).toBeNull();
    await act(async () => coordinator!.refreshHead(NOW_S - 600, NOW_S + 3601, 86_400));
    await until(() => q('chart-live') !== null && /as of/.test(text('chart-live')), 'the head');
    // The range slid an hour: it starts an hour later, and the buckets of that hour are gone from the total.
    expect(text('chart-live')).toBe('following live: the chart covers 2026-11-29 13:30:00 – 2026-11-30 13:34:57 UTC; as of 12:34:56');
    const button = [...el.querySelectorAll('button')].find((x) => x.textContent === 'Table')!;
    await act(async () => button.click());
    const rows = [...document.querySelectorAll('[data-testid="chart-table"] tbody tr')].map((tr) => [tr.children[0]!.textContent, tr.children[1]!.textContent]);
    expect(rows[0]).toEqual(['2026-11-29 13:30:00 UTC', '2026-11-29 13:40:00 UTC']);
    expect(rows.at(-1)).toEqual(['2026-11-30 13:30:00 UTC', '2026-11-30 13:34:57 UTC']);
    expect(text('chart-total')).toMatch(/^[\d,]+$/);
  });

  it('says so when the series overlap instead of stacking them', async () => {
    await open({ range: days(1), by: 'body.tags' });
    await until(done, 'the count');
    expect(text('chart-overlap')).toMatch(/several values of tags/);
    expect(q('chart-short')).toBeNull();
  });
});

describe('the legend and the focus', () => {
  it('after Exclude from the legend the focus stays in the chart, never on the page body', async () => {
    await open({ range: days(1), zone: 'utc' });
    await until(done, 'the count');
    const trigger = el.querySelector<HTMLElement>('[data-testid="chart-legend"] li[data-series="level=error"] button')!;
    await act(async () => trigger.focus());
    await act(async () => void trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })));
    await until(() => document.querySelector('[role="menu"]') !== null, 'the menu');
    const exclude = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Exclude')!;
    await act(async () => exclude.click());
    expect(addressStore().get().address.w).toEqual([{ key: 'level', op: 'not_in', values: ['error'] }]);
    await until(done, 'the new count');
    expect(legend().some((x) => x.id === 'level=error')).toBe(false);
    expect(document.activeElement).not.toBe(document.body);
    expect(el.contains(document.activeElement)).toBe(true);
  });
});
