// @vitest-environment jsdom
// The record panel in a DOM emulation, with the fake plugin answering in-process through the page's client.
// The loaded rows are published into the shared store as the list would.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configureClient, transportWith } from '../../api/client';
import { rowsSpec, SettledCache, type RowsAcc } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { Row, RowsAnswer, RowsRequest } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS, type Scenario } from '../../fake/headers';
import { handle } from '../../fake/plugin';
import { rowsStore } from '../../state/rows';
import { addressStore } from '../../state/store';
import { GROUP_FIRST } from './RecordFields';
import { RecordPanel } from './RecordPanel';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);

const calls: Record<string, unknown>[] = [];
const callsOf = (op: string) => calls.filter((c) => c.op === op);

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      calls.push(body);
      const reply = handle(body, { scenario: (h.get(FAKE_HEADERS.scenario) ?? 'small') as Scenario, seed: 1, nowMs: NOW });
      await new Promise((r) => setTimeout(r, 2));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

/** Pages of rows straight from the fake, as the list would have loaded them. */
function loadRows(scenario: Scenario, pages = 1, limit = 200): RowsAcc {
  const req: RowsRequest = { op: 'rows', query: { after: NOW_S - 86400, before: NOW_S + 1, where: [] }, limit, direction: 'backward' };
  let acc = rowsSpec.empty(req);
  let next: RowsRequest = req;
  for (let i = 0; i < pages; i++) {
    const answer = JSON.parse(handle(next, { scenario, seed: 1, nowMs: NOW }).body) as RowsAnswer;
    acc = rowsSpec.add(acc, answer);
    if (!answer.status.next) break;
    next = { ...req, next: answer.status.next };
  }
  return acc;
}

let root: Root | null = null;
let el: HTMLElement;

async function open(params: Record<string, string>, scenario: Scenario = 'small') {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport: transportWith({ [FAKE_HEADERS.scenario]: scenario }), cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <TooltipProvider>
        <PartsEnvProvider env={env}>
          <RecordPanel />
        </PartsEnvProvider>
      </TooltipProvider>,
    ),
  );
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  rowsStore().clear();
  calls.length = 0;
});

const q = (id: string) => el.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;
const button = (text: string) => [...el.querySelectorAll('button')].find((b) => b.textContent?.trim().startsWith(text)) as HTMLButtonElement | undefined;
const rec = () => addressStore().get().address.rec;

async function until(cond: () => boolean, what: string, ms = 5000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

async function click(b: HTMLElement | undefined | null) {
  if (!b) throw new Error('no such button');
  await act(async () => b.click());
}

async function key(target: HTMLElement, k: string) {
  await act(async () => target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true })));
}

async function type(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function publish(acc: RowsAcc) {
  rowsStore().publishAcc('test', acc);
}

describe('the record panel', () => {
  it('shows a loaded row at once, without asking `record`', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[3]!;
    await open({ rec: row.id });
    expect(q('record-panel')!.dataset.record).toBe(row.id);
    expect(q('record-time')!.textContent).toMatch(/\d{2}:\d{2}:\d{2}\.\d{9}/);
    expect(q('record-time-source')!.textContent).toContain(row.t_source === 'record' ? 'record time' : 'time');
    expect(q('record-level')!.querySelector('[data-level]')!.getAttribute('data-level')).toBe(row.level ?? 'none');
    expect(q('group-resource')!.textContent).toContain('service.name');
    expect(callsOf('record')).toEqual([]);
  });

  it('moves through the loaded rows with the arrow keys and the buttons', async () => {
    const acc = loadRows('small');
    publish(acc);
    const ids = acc.rows.map((r) => r.id);
    await open({ rec: ids[3]! });
    const panel = q('record-panel')!;
    await key(panel, 'ArrowDown');
    expect(rec()).toBe(ids[4]);
    await key(panel, 'ArrowUp');
    await key(panel, 'ArrowUp');
    expect(rec()).toBe(ids[2]);
    // Keys typed in the search box stay there.
    await key(q('record-filter')!, 'ArrowDown');
    expect(rec()).toBe(ids[2]);
    await click(button('↓ Next'));
    expect(rec()).toBe(ids[3]);
    await click(button('↑ Previous'));
    expect(rec()).toBe(ids[2]);
    expect(callsOf('record')).toEqual([]);
  });

  it('filters the fields of the record by name and value', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[0]!;
    const resource = acc.resources[row.resource]!;
    const host = resource.find(([k]) => k === 'host.name')![1];
    await open({ rec: row.id });
    await type(q('record-filter') as HTMLInputElement, host);
    const resourceGroup = q('group-resource')!;
    expect(resourceGroup.textContent).toMatch(/Resource \(1 of \d+\)/);
    expect([...resourceGroup.querySelectorAll('[data-testid="entry-values"]')].map((e) => e.getAttribute('data-path'))).toEqual(['resource.attributes.host.name']);
    await type(q('record-filter') as HTMLInputElement, 'zzz-no-such-thing');
    expect(el.textContent).toContain('No field of this record matches');
    expect(q('group-resource')).toBeNull();
  });

  it('folds a group and keeps it folded on the next record', async () => {
    const acc = loadRows('small');
    publish(acc);
    await open({ rec: acc.rows[0]!.id });
    await click(q('group-resource')!.querySelector('button'));
    expect(q('group-resource')!.dataset.folded).toBe('true');
    expect(q('group-resource')!.querySelector('[data-testid="entry-values"]')).toBeNull();
    await key(q('record-panel')!, 'ArrowDown');
    expect(q('group-resource')!.dataset.folded).toBe('true');
  });

  it('asks `record` for a record that is not loaded, and says when it no longer exists', async () => {
    const acc = loadRows('small');
    await open({ rec: acc.rows[5]!.id });
    await until(() => q('record-fields') !== null, 'the record');
    expect(callsOf('record')).toEqual([{ op: 'record', id: acc.rows[5]!.id }]);
    expect(button('↓ Next')!.disabled).toBe(true);
    await act(async () => root?.unmount());
    el.remove();

    await open({ rec: `${BigInt(NOW_S - 90 * 86400) * 1_000_000_000n}.0.0` });
    await until(() => q('record-gone') !== null, 'gone');
    expect(q('record-gone')!.textContent).toContain('no longer exists');
  });

  it('loads cut values whole on demand', async () => {
    const acc = loadRows('default', 20);
    const row = acc.rows.find((r) => (r.cut?.length ?? 0) > 0);
    expect(row, 'a row with a cut value in the fake data').toBeDefined();
    publish(acc);
    await open({ rec: row!.id }, 'default');
    expect(el.querySelectorAll('[data-testid="cut-note"]').length).toBe(row!.cut!.length);
    expect(callsOf('record')).toEqual([]);
    await click(button('Load whole'));
    await until(() => el.querySelectorAll('[data-testid="cut-note"]').length === 0, 'the whole values');
    expect(callsOf('record')).toEqual([{ op: 'record', id: row!.id }]);
    // The value is folded; "show all" shows it whole.
    const [key0, full] = row!.cut![0]!;
    const value = [...el.querySelectorAll('[data-testid="entry-values"]')].find((e) => e.getAttribute('data-path') === key0) ?? q('group-body');
    await click([...value!.querySelectorAll('button')].find((b) => b.textContent?.startsWith('show all')));
    const text = value!.querySelector('[data-testid="value"] button')!.textContent!;
    expect(new TextEncoder().encode(text).length).toBe(full);
  });

  it('keeps a wide record usable: the first entries, then all on demand', async () => {
    const acc = loadRows('wide');
    const row = acc.rows.reduce((a, b) => (b.fields.length > a.fields.length ? b : a));
    const attrs = new Set(row.fields.filter(([k]) => k.startsWith('attributes.')).map(([k]) => k)).size;
    expect(attrs).toBeGreaterThan(GROUP_FIRST);
    publish(acc);
    await open({ rec: row.id }, 'wide');
    const group = () => q('group-attributes')!;
    expect(group().querySelectorAll('[data-testid="entry-values"]').length).toBe(GROUP_FIRST);
    await click(button(`Show all ${attrs}`));
    expect(group().querySelectorAll('[data-testid="entry-values"]').length).toBe(attrs);
  });

  it('shows the record as OTLP JSON, with cut values loaded whole', async () => {
    const acc = loadRows('default', 20);
    const row = acc.rows.find((r) => (r.cut?.length ?? 0) > 0)!;
    publish(acc);
    await open({ rec: row.id }, 'default');
    await click(button('OTLP JSON'));
    await until(() => q('otlp-cut') === null, 'the whole values');
    const json = JSON.parse(q('otlp-json')!.textContent!) as { resourceLogs: { resource: { attributes: { key: string }[] }; scopeLogs: { logRecords: Record<string, unknown>[] }[] }[] };
    const lr = json.resourceLogs[0]!.scopeLogs[0]!.logRecords[0]!;
    expect(lr.observedTimeUnixNano ?? lr.timeUnixNano).toBeDefined();
    expect(json.resourceLogs[0]!.resource.attributes.map((a) => a.key)).toContain('service.name');
    expect(q('otlp-json')!.textContent!.length).toBeGreaterThan(row.cut![0]![1]);
    expect(callsOf('record')).toHaveLength(1);
  });

  it('copies a link to the record with an absolute range and the list anchored at it', async () => {
    const writeText = vi.fn(async (_s: string) => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[2]!;
    await open({ rec: row.id, range: '24h' });
    await click(button('Copy link to this record'));
    const url = new URL(writeText.mock.calls[0]![0]);
    expect(url.searchParams.get('rec')).toBe(row.id);
    expect(url.searchParams.get('anchor')).toBe(row.id);
    expect(url.searchParams.get('range')).toMatch(/^\d+-\d+$/);
  });

  it('sets the query to the trace and the range to an hour on each side', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows.find((r) => r.trace_id)!;
    await open({ rec: row.id, q: 'some text' });
    await click(button('Logs of this trace'));
    const a = addressStore().get().address;
    const s = Number(BigInt(row.t) / 1_000_000_000n);
    expect({ w: a.w, q: a.q, range: a.range, rec: a.rec }).toEqual({
      w: [{ key: 'trace_id', op: 'in', values: [row.trace_id] }],
      q: '',
      range: { kind: 'absolute', after: s - 3600, before: s + 3601 },
      rec: row.id,
    });
  });
});

describe('around this record', () => {
  const rowsCalls = () => callsOf('rows').filter((c) => c.next === undefined) as unknown as RowsRequest[];

  it('opens on the first source, asks both sides anchored at the record, and marks it in the middle', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row: Row = acc.rows.find((r) => acc.resources[r.resource]!.some(([k]) => k === 'k8s.pod.name'))!;
    const res = acc.resources[row.resource]!;
    const pod = res.find(([k]) => k === 'k8s.pod.name')![1];
    const svc = res.find(([k]) => k === 'service.name')?.[1] ?? null;
    await open({ rec: row.id, w: 'in,level,error' });
    await click(button('Around this record'));
    expect(addressStore().get().address.around).toBe('k8s.pod.name');
    expect(q('around-source')!.textContent).toBe(`same pod: ${pod}`);
    await until(() => q('around-older')?.dataset.state !== 'loading' && q('around-newer')?.dataset.state !== 'loading', 'both sides');
    const where = [
      { key: 'resource.attributes.service.name', op: 'in', values: [svc] },
      { key: 'resource.attributes.k8s.pod.name', op: 'in', values: [pod] },
    ];
    // The page's own conditions are not part of it.
    expect(rowsCalls().map((c) => ({ direction: c.direction, anchor: c.anchor, where: c.query.where }))).toEqual([
      { direction: 'backward', anchor: { id: row.id }, where },
      { direction: 'forward', anchor: { id: row.id }, where },
    ]);
    const items = [...el.querySelectorAll('[data-testid="around"] li')].map((li) => (li as HTMLElement).dataset);
    const mid = items.findIndex((d) => d.testid === 'around-record');
    expect(items[mid]!.id).toBe(row.id);
    expect(items.length).toBeGreaterThan(1);
    // Older lines above it, newer below, in time order.
    const ts = items.map((d) => BigInt(d.id!.split('.')[0]!));
    expect([...ts].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))).toEqual(ts);
  });

  it('widens to the service and opens a line as the record', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[0]!;
    await open({ rec: row.id });
    await click(button('Around this record'));
    await click(button('whole service'));
    expect(addressStore().get().address.around).toBe('service');
    expect(q('around-source')!.textContent).toMatch(/^same service: /);
    await until(() => el.querySelectorAll('[data-testid="around-line"]').length > 0, 'lines');
    const last = rowsCalls().at(-1)!;
    expect(last.query.where).toHaveLength(1);
    const line = el.querySelector('[data-testid="around-line"]') as HTMLElement;
    await click(line.querySelector('button'));
    expect(addressStore().get().address).toMatchObject({ rec: line.dataset.id, around: null });
  });

  it('opens from a link: the record asked with `record`, then the lines', async () => {
    const acc = loadRows('small');
    const row = acc.rows[7]!;
    await open({ rec: row.id, around: 'host.name' });
    await until(() => q('around-source') !== null, 'the around view');
    expect(q('around-source')!.textContent).toMatch(/^same host: /);
    expect(callsOf('record')).toHaveLength(1);
    await until(() => q('around-older')?.dataset.state !== 'loading', 'the older side');
  });
});
