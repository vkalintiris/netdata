// @vitest-environment jsdom
// The download panel against the fake plugin in-process, collecting in memory (the DOM emulation has no
// File System Access API): every matching record once, the list's order and columns, and a failure.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { RowsRequest } from '../../api/wire';
import { FAKE_HEADERS, type FailKind, type Scenario } from '../../fake/headers';
import { handle, truth } from '../../fake/plugin';
import { DownloadController } from './controller';
import { DownloadPanel } from './Download';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
vi.setConfig({ testTimeout: 60_000, hookTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const RANGE = `${NOW_S - 3600}-${NOW_S + 1}`;

const rowsCalls: RowsRequest[] = [];

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      if (body.op === 'rows') rowsCalls.push(body);
      await new Promise((r) => setTimeout(r, 1));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      const fail = h.get(FAKE_HEADERS.fail) as FailKind | null;
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'default') as Scenario, seed: 1, nowMs: NOW, ...(fail ? { fail } : {}) });
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

let root: Root | null = null;
let el: HTMLElement;
let saved: { name: string; text: string }[] = [];

async function open(params: Record<string, string>, headers: Record<string, string> = {}) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), range: RANGE, ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: 'default', ...headers }), cache: new SettledCache() };
  const controller = new DownloadController();
  const save = (name: string, blob: Blob) => void blob.text().then((text) => saved.push({ name, text }));
  await act(async () =>
    root!.render(
      <PartsEnvProvider env={env}>
        <DownloadPanel controller={controller} save={save} disk={false} />
      </PartsEnvProvider>,
    ),
  );
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  rowsCalls.length = 0;
  saved = [];
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;

async function until(cond: () => boolean, what: string, ms = 30_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

const ended = () => q('download-status')?.dataset.state === 'ended' && saved.length + (q('download-end')?.textContent?.includes('no file') ? 1 : 0) > 0;

describe('the download panel', () => {
  it('says it collects in memory, then saves every matching record once as NDJSON', async () => {
    await open({ w: 'in,level,error' });
    expect(q('download-way')?.textContent).toMatch(/collected in memory and saved as one file when the download ends\. It stops at 100,000 rows or 100 MB\./);
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(q('download-status')?.dataset.end).toBe('complete');

    const t = truth({ scenario: 'default', seed: 1, nowMs: NOW }, { op: 'stats', query: rowsCalls[0]!.query, timeline: { step: 3600, origin: 0 } } as never);
    const matches = t.timeline!.buckets.reduce((s, b) => s + b.count, 0);
    const lines = saved[0]!.text.split('\n').filter((l) => l !== '');
    expect(saved[0]!.name).toBe(`otel-logs-${NOW_S - 3600}-${NOW_S + 1}.ndjson`);
    expect(lines).toHaveLength(matches);
    const times = lines.map((l) => {
      const rec = JSON.parse(l).resourceLogs[0].scopeLogs[0].logRecords[0];
      return BigInt(rec.timeUnixNano ?? rec.observedTimeUnixNano ?? 0);
    });
    expect(times.every((t, i) => i === 0 || t <= times[i - 1]! || t === 0n)).toBe(true);
    expect(q('download-end')?.textContent).toBe(`Complete: every matching record, ${matches.toLocaleString('en-US')} rows (${q('download-progress')!.textContent!.split(', ')[1]!.split(';')[0]}), saved.`);
    expect(rowsCalls.every((r) => r.direction === 'backward' && r.limit === 500)).toBe(true);
  });

  it('follows the list’s order and offers its columns for CSV', async () => {
    await open({ order: 'oldest', cols: 'resource.attributes.host.name', w: 'in,level,fatal' });
    await act(async () => (q('format-csv') as HTMLInputElement).click());
    const labels = [...q('download-columns')!.querySelectorAll('label')].map((l) => l.textContent);
    expect(labels).toEqual(['time (UTC)', 'level', 'service', 'message', 'host.name']);
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(rowsCalls[0]!.direction).toBe('forward');
    const lines = saved[0]!.text.split('\r\n');
    expect(lines[0]).toBe('time (UTC),level,service,message,resource.attributes.host.name');
    expect(lines[1]).toMatch(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{9},fatal,/);
  });

  it('a failure says so and saves nothing when nothing was collected', async () => {
    await open({}, { [FAKE_HEADERS.scenario]: 'failing', [FAKE_HEADERS.fail]: 'bad_request' });
    await act(async () => q('download-start')!.click());
    await until(() => q('download-status')?.dataset.state === 'ended', 'the end');
    expect(q('download-status')?.dataset.end).toBe('failed');
    expect(q('download-end')?.textContent).toMatch(/^Failed: .*The file is partial: 0 rows \(0 B\) collected, so no file was saved\.$/);
    expect(saved).toEqual([]);
  });
});
