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
import { StatsProvider } from '../../state/stats';
import { DownloadController, openDownloadDialog } from './controller';
import { DownloadButton, DownloadDialog, DownloadPanel } from './Download';
import { fileName } from './encode';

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
let controller: DownloadController;

async function open(params: Record<string, string>, headers: Record<string, string> = {}) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), range: RANGE, ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: 'default', ...headers }), cache: new SettledCache() };
  controller = new DownloadController();
  const save = (name: string, blob: Blob) => void blob.text().then((text) => saved.push({ name, text }));
  await act(async () =>
    root!.render(
      <PartsEnvProvider env={env}>
        <StatsProvider>
          <DownloadPanel controller={controller} save={save} disk={false} />
        </StatsProvider>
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
    await open({ w: 'in,level,error', zone: 'utc' });
    expect(q('download-way')?.textContent).toMatch(
      /collected in memory and saved as one file when the download ends\. It stops at 100,000 rows or 100 MB: the file then holds the rows up to that point, and the end says it is partial\./,
    );
    // What will be downloaded, in words, with the count once the page has it.
    await until(() => /^Count: [\d,]+ records? match\.$/.test(q('download-count')?.textContent ?? ''), 'the count');
    const what = q('download-what')!.textContent!;
    expect(what).toContain(`Range: ${new Date((NOW_S - 3600) * 1000).toISOString().slice(0, 19).replace('T', ' ')} UTC to `);
    expect(what).toContain('fixed when you start.');
    expect(what).toContain('Conditions: level is error.');
    expect(what).toContain('File: NDJSON, newest first.');
    expect(q('download-live')).toBeNull();
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(q('download-status')?.dataset.end).toBe('complete');

    const t = truth({ scenario: 'default', seed: 1, nowMs: NOW }, { op: 'stats', query: rowsCalls[0]!.query, timeline: { step: 3600, origin: 0 } } as never);
    const matches = t.timeline!.buckets.reduce((s, b) => s + b.count, 0);
    const lines = saved[0]!.text.split('\n').filter((l) => l !== '');
    expect(saved[0]!.name).toBe(fileName('ndjson', NOW_S - 3600, NOW_S + 1));
    expect(lines).toHaveLength(matches);
    expect(q('download-count')).toBeNull();
    expect(q('download-what-running')!.textContent).toContain(`${matches.toLocaleString('en-US')} records match`);
    // NDJSON keeps the types OTLP gives them: the severity number is a number.
    const rec = JSON.parse(lines[0]!).resourceLogs[0].scopeLogs[0].logRecords[0];
    expect(typeof rec.severityNumber).toBe('number');
    const times = lines.map((l) => {
      const rec = JSON.parse(l).resourceLogs[0].scopeLogs[0].logRecords[0];
      return BigInt(rec.timeUnixNano ?? rec.observedTimeUnixNano ?? 0);
    });
    expect(times.every((t, i) => i === 0 || t <= times[i - 1]! || t === 0n)).toBe(true);
    expect(q('download-end')?.textContent).toBe(`Complete: every matching record, ${matches.toLocaleString('en-US')} rows (${q('download-progress')!.textContent!.split(', ')[1]!.split(' written')[0]}), saved.`);
    expect(rowsCalls.every((r) => r.direction === 'backward' && r.limit === 500)).toBe(true);
  });

  it('downloads the first N rows when asked, and says the file holds what was asked', async () => {
    await open({ zone: 'utc' });
    const input = q('rows-count') as HTMLInputElement;
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    await act(async () => {
      setter.call(input, '0');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect([(q('rows-some') as HTMLInputElement).checked, (q('download-start') as HTMLButtonElement).disabled]).toEqual([true, true]);
    await act(async () => {
      setter.call(input, '700');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(q('download-what')!.textContent).toContain('File: NDJSON, newest first, the first 700 rows.');
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(q('download-status')?.dataset.end).toBe('count');
    expect(saved[0]!.text.split('\n').filter((l) => l !== '')).toHaveLength(700);
    expect(q('download-end')?.textContent).toMatch(/^Done: the first 700 rows \(.+\), as asked, saved\. More records match\.$/);
  });

  it('keeps the CSV choices laid out, hidden, under NDJSON, so the dialog keeps its height', async () => {
    await open({});
    expect(q('download-columns')!.className).toContain('invisible');
    expect(q('download-columns')!.getAttribute('aria-hidden')).toBe('true');
    await act(async () => (q('format-csv') as HTMLInputElement).click());
    expect(q('download-columns')!.className).not.toContain('invisible');
  });

  it('follows the list’s order and offers its columns for CSV', async () => {
    await open({ order: 'oldest', cols: 'resource.attributes.host.name', w: 'in,level,fatal' });
    await act(async () => (q('format-csv') as HTMLInputElement).click());
    const labels = [...q('download-column-list')!.querySelectorAll('label')].map((l) => l.textContent);
    expect(labels).toEqual(['time (UTC)', 'level', 'service', 'message', 'host.name']);
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(rowsCalls[0]!.direction).toBe('forward');
    const lines = saved[0]!.text.split('\r\n');
    expect(lines[0]).toBe('time (UTC),level,service,message,resource.attributes.host.name');
    expect(lines[1]).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{9}Z,fatal,/);
  });

  it('starts a new download from the format of the last one', async () => {
    await open({ w: 'in,level,fatal' });
    expect((q('format-ndjson') as HTMLInputElement).checked).toBe(true);
    await act(async () => (q('format-csv') as HTMLInputElement).click());
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    await act(async () => q('download-again')!.click());
    expect((q('format-csv') as HTMLInputElement).checked).toBe(true);
    expect(q('download-columns')).not.toBeNull();
  });

  it('names what its issue lines speak of, as the page does, with a capital letter', async () => {
    await open({ range: `${NOW_S - 3 * 86400}-${NOW_S + 1}`, w: 'in,level,fatal' });
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    // In the order the walk met them, which depends on its pages: sorted here (by text).
    const lines = [...q('download-issues')!.querySelectorAll('li')].map((li) => li.textContent).sort();
    expect(lines).toEqual([
      expect.stringMatching(/^Among the files the download has read: [\d,]+ files? only in remote storage could not be fetched: this kind of request does not fetch such files$/),
      expect.stringMatching(/^Among the files the download has read: [\d,]+ files? could not be read \(simulated corruption\)$/),
    ]);
  });

  it('offers exact values for CSV, said in one line', async () => {
    await open({ w: 'in,level,fatal' });
    await act(async () => (q('format-csv') as HTMLInputElement).click());
    expect(q('download-exact')!.closest('label')!.textContent).toBe('Exact values (no apostrophe before =, +, - or @)');
    expect(q('download-exact-words')!.textContent).toBe('A value that starts with =, +, - or @ gets a leading apostrophe, so that a spreadsheet does not run it as a formula.');
    await act(async () => (q('download-exact') as HTMLInputElement).click());
    expect(q('download-exact-words')!.textContent).toMatch(/^Values are written exactly as sent\./);
    await act(async () => q('download-start')!.click());
    await until(ended, 'the end');
    expect(q('download-what-running')!.textContent).toContain('CSV, exact values');
  });

  it('pauses between pages and resumes', async () => {
    await open({ range: `${NOW_S - 3 * 86400}-${NOW_S + 1}` });
    await act(async () => q('download-start')!.click());
    await until(() => q('download-pause') !== null, 'the start');
    await act(async () => q('download-pause')!.click());
    await until(() => q('download-status')?.dataset.paused === 'true', 'the pause');
    expect(q('download-left')!.textContent).toBe('Paused before the next page. What was written stays; the file stays open.');
    const asked = rowsCalls.length;
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    // At most the page in flight when paused was asked.
    expect(rowsCalls.length).toBeLessThanOrEqual(asked + 1);
    const held = rowsCalls.length;
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    expect(rowsCalls.length).toBe(held);
    await act(async () => q('download-resume')!.click());
    await until(() => rowsCalls.length > held, 'more pages');
    await act(async () => q('download-stop')!.click());
    await until(() => q('download-status')?.dataset.state === 'ended', 'the end');
    expect(q('download-status')?.dataset.end).toBe('stopped');
  });

  it('the tools button opens the wide dialog, which lives apart from it', async () => {
    await open({});
    await act(async () =>
      root!.render(
        <PartsEnvProvider env={{ transport: transportWith({}), cache: new SettledCache() }}>
          <StatsProvider>
            <DownloadButton />
            <DownloadDialog />
          </StatsProvider>
        </PartsEnvProvider>,
      ),
    );
    expect(q('download-open')!.textContent).toBe('Download');
    await act(async () => q('download-open')!.click());
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('Download the matching records');
    expect(document.querySelector('[data-testid=download-setup]')).not.toBeNull();
    // The button can go (the narrow windows' menu closing); the dialog stays.
    await act(async () =>
      root!.render(
        <PartsEnvProvider env={{ transport: transportWith({}), cache: new SettledCache() }}>
          <StatsProvider>
            <DownloadDialog />
          </StatsProvider>
        </PartsEnvProvider>,
      ),
    );
    expect(document.querySelector('[data-testid=download-setup]')).not.toBeNull();
    await act(async () => openDownloadDialog(false));
    expect(document.querySelector('[data-testid=download-setup]')).toBeNull();
  });

  it('while the page follows live, says the range is fixed at the start and that later lines are not in the file', async () => {
    await open({ range: '15m' });
    expect(q('download-what')!.textContent).toContain('Range: the last 15 minutes up to the moment you start, fixed then.');
    expect(q('download-live')!.textContent).toBe('The page follows live: lines that arrive after you start are not in the file.');
    await until(() => /^Count: [\d,]+ records? match now/.test(q('download-count')!.textContent!), 'the count now');
    expect(q('download-count')!.textContent).toMatch(/^Count: [\d,]+ records? match now( \(still counting\))?\. Lines that arrive before you start are in the file too\.$/);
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
