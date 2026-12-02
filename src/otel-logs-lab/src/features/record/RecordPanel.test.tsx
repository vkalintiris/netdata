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
import { registeredShortcuts } from '../../state/keys';
import { rowsStore } from '../../state/rows';
import { addressStore, useAddressParams } from '../../state/store';
import { AroundView } from './AroundView';
import { bytesText } from './model';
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

/** The panel, and the view over the list while `lv` names it, as the frame places them. */
function Page() {
  const { lv } = useAddressParams('lv');
  return (
    <>
      {lv === 'around' ? <AroundView /> : null}
      <RecordPanel />
    </>
  );
}

// The DOM emulation has no layout; the virtual lists measure their box through these.
const sizes = { clientHeight: 600, clientWidth: 800 };
const savedSizes = new Map<string, PropertyDescriptor | undefined>();
beforeAll(() => {
  for (const [k, v] of Object.entries(sizes)) {
    savedSizes.set(k, Object.getOwnPropertyDescriptor(HTMLElement.prototype, k));
    Object.defineProperty(HTMLElement.prototype, k, { configurable: true, get: () => v });
  }
});
afterAll(() => {
  for (const [k, d] of savedSizes) if (d) Object.defineProperty(HTMLElement.prototype, k, d);
});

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
          <Page />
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

const settledSide = (side: 'older' | 'newer') => !['idle', 'loading', 'busy'].includes(q('around')?.dataset[side] ?? 'loading');

/** The emulation scrolls without a scroll event; the virtual list draws the lines in view on one. */
async function scrolled() {
  await act(async () => q('around-scroll')?.dispatchEvent(new Event('scroll')));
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

  it('holds what it lays out of view inside its scrolling part, so the panel over a narrow list never scrolls away', async () => {
    const acc = loadRows('small');
    publish(acc);
    await open({ rec: acc.rows[3]!.id });
    // The hidden words for screen readers (`sr-only`) are positioned: the tab panel must be their containing
    // block, else they stretch the frame's overlay, which then scrolls the whole panel out of view.
    const panel = el.querySelector('[data-testid="record-panel"] [role="tabpanel"]')!;
    expect(panel.querySelector('.sr-only')).not.toBeNull();
    expect(panel.classList.contains('relative')).toBe(true);
  });

  it("wraps the facts' values, the time included, so the panel at its least never scrolls sideways", async () => {
    const acc = loadRows('small');
    publish(acc);
    await open({ rec: acc.rows[3]!.id });
    // The emulation has no layout: the rules are read from the classes. The time and its zone have no space
    // between them: the time wraps before its zone, and a value wraps anywhere.
    const facts = q('record-facts')!.classList;
    expect(['[&_dd]:[overflow-wrap:anywhere]', '[&_time]:inline-flex', '[&_time]:flex-wrap'].filter((c) => !facts.contains(c))).toEqual([]);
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
    expect(el.textContent).toContain('Nothing in this record matches');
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

  it('says in one line when the open record is not among the lines of the current search', async () => {
    const acc = loadRows('small');
    const row = acc.rows[5]!;
    await open({ rec: row.id, range: '1d' });
    await until(() => q('record-fields') !== null, 'the record');
    // Not loaded, in the window: one row asked from the record itself; it is the record.
    await until(() => callsOf('rows').length === 1, 'the check');
    expect(callsOf('rows')[0]).toMatchObject({ limit: 1, direction: 'backward', anchor: { id: row.id, inclusive: true } });
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    expect(q('record-not-in-question')).toBeNull();
    await act(async () => addressStore().set('query', { w: [{ key: 'level', op: 'in', values: [row.level === 'fatal' ? 'trace' : 'fatal'] }] }));
    await until(() => q('record-not-in-question') !== null, 'the line');
    expect(q('record-not-in-question')!.textContent).toBe('This record is not among the lines of the current search.');
    // A range that does not hold it says so without asking.
    const asked = callsOf('rows').length;
    await act(async () => addressStore().set('time', { range: { kind: 'absolute', after: NOW_S - 60, before: NOW_S } }));
    expect(q('record-not-in-question')).not.toBeNull();
    expect(callsOf('rows').length).toBe(asked);
  });

  it('says a link whose record id cannot be read names no record, without a Retry that cannot help', async () => {
    await open({ rec: 'not-an-id' });
    await until(() => q('record-bad-id') !== null, 'the words');
    expect(q('record-bad-id')!.textContent).toBe(
      'This link does not name a record: its record id is not one the agent can read. Check that the whole link was copied.',
    );
    expect(button('Retry')).toBeFalsy();
    expect(callsOf('record')).toEqual([{ op: 'record', id: 'not-an-id' }]);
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
    // The value is folded; "show all" says its whole size.
    const [key0, full] = row!.cut![0]!;
    const value = [...el.querySelectorAll('[data-testid="entry-values"]')].find((e) => e.getAttribute('data-path') === key0) ?? q('group-body');
    const showAll = [...value!.querySelectorAll('button')].find((b) => b.textContent?.startsWith('show all'))!;
    expect(showAll.textContent).toContain(bytesText(full));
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
    const maxCut = (r: Row) => Math.max(...(r.cut ?? []).map(([, n]) => n));
    const row = acc.rows.filter((r) => (r.cut?.length ?? 0) > 0).reduce((a, b) => (maxCut(b) < maxCut(a) ? b : a));
    publish(acc);
    await open({ rec: row.id }, 'default');
    await click(button('OTLP JSON'));
    await until(() => q('otlp-cut') === null, 'the whole values');
    // The JSON is long enough to be drawn in part; the copy is the whole of it.
    const writeText = vi.fn(async (_s: string) => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await click(button('Copy JSON'));
    const text = writeText.mock.calls[0]![0];
    const json = JSON.parse(text) as { resourceLogs: { resource: { attributes: { key: string }[] }; scopeLogs: { logRecords: Record<string, unknown>[] }[] }[] };
    const lr = json.resourceLogs[0]!.scopeLogs[0]!.logRecords[0]!;
    expect(lr.observedTimeUnixNano ?? lr.timeUnixNano).toBeDefined();
    expect(json.resourceLogs[0]!.resource.attributes.map((a) => a.key)).toContain('service.name');
    expect(text.length).toBeGreaterThan(maxCut(row));
    // OTLP JSON has a number where the wire has text.
    expect(typeof lr.severityNumber === 'number' || lr.severityNumber === undefined).toBe(true);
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
    expect(url.searchParams.get('anchor')).toBe(`t:${row.t}`);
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

describe('the record from the shared pieces', () => {
  it('says a record that cannot be read is not gone, and offers Retry', async () => {
    const acc = loadRows('small');
    const ds = acc.rows.find((r) => r.fields.some(([k, v]) => k === 'attributes.lab.case' && v === 'unreadable'));
    expect(ds, 'a record marked unreadable in the fake data').toBeDefined();
    await open({ rec: ds!.id });
    await until(() => q('record-unreadable') !== null, 'unreadable');
    expect(q('record-unreadable')!.textContent).toContain('could not be read');
    expect(q('record-unreadable')!.textContent).toContain('It still exists');
    expect(q('record-gone')).toBeNull();
    await click(button('Retry'));
    await until(() => callsOf('record').length === 2, 'the retry');
  });

  it('a record too large to answer (R11): plain words with its size, no Retry', async () => {
    const acc = loadRows('small');
    const row = acc.rows.find((r) => r.fields.some(([k, v]) => k === 'attributes.lab.case' && v === 'too-large'));
    expect(row, 'a record marked too-large in the fake data').toBeDefined();
    await open({ rec: row!.id });
    await until(() => q('record-too-large') !== null, 'too large');
    expect(q('record-too-large')!.textContent).toBe('This record is too large to show: it takes 8.6 MiB, more than the agent sends for one record, even with its values cut.');
    expect(q('record-too-large')!.querySelector('button')).toBeNull();
  });

  it('a record the agent sends cut (R11): each cut value with its full size, no "Load whole", no menu; the JSON marked as not whole', async () => {
    const acc = loadRows('small');
    const row = acc.rows.find((r) => r.fields.some(([k, v]) => k === 'attributes.lab.case' && v === 'cut-record'));
    expect(row, 'a record marked cut-record in the fake data').toBeDefined();
    // Not among the loaded rows: the panel asks `record`, which answers it cut.
    await open({ rec: row!.id });
    await until(() => q('cut-note') !== null, 'the cut note');
    expect(q('cut-note')!.textContent).toMatch(/^Cut by the plugin; 1\.4 MiB in full\. The agent does not send this record whole\.$/);
    expect(q('cut-note')!.querySelector('button')).toBeNull();
    expect(q('cut-note')!.closest('[data-testid=value]')!.querySelector('[aria-haspopup=menu]')).toBeNull();
    await click(button('OTLP JSON'));
    expect(q('otlp-cut')!.textContent).toContain('not the whole record');
    expect(button('Copy JSON (values cut)')).toBeDefined();
    expect(callsOf('record')).toHaveLength(1);
  });

  it('shows the level with what it comes from, the service, and copy-only menus for times', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows.find((r) => r.severity_number !== undefined)!;
    await open({ rec: row.id });
    expect(q('record-level-source')!.textContent).toMatch(/from the severity (number|text)/);
    expect(q('record-service')!.textContent).toBeTruthy();
    await act(async () => {
      const b = q('record-time')!.querySelector('button')!;
      b.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, ctrlKey: false }));
      b.click();
    });
    const items = [...document.querySelectorAll('[role="menuitem"]')].map((m) => m.textContent);
    expect(items).toEqual(['Copy']);
  });
});

describe('searching within the record', () => {
  it('marks every match, counts them, steps through them, and unfolds a group that holds the current one', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[0]!;
    const host = acc.resources[row.resource]!.find(([k]) => k === 'host.name')![1];
    await open({ rec: row.id });
    await click(q('group-resource')!.querySelector('button'));
    expect(q('group-resource')!.dataset.folded).toBe('true');
    await type(q('record-filter') as HTMLInputElement, host);
    await until(() => q('record-search-count') !== null, 'the count');
    expect(q('record-search-count')!.textContent).toMatch(/^1 of \d+ match/);
    // The only match is in the folded group: it is the current one, so the group opens for it.
    expect(q('group-resource')!.dataset.folded).toBe('false');
    expect(q('group-resource')!.querySelector('mark[data-current]')!.textContent!.toLowerCase()).toBe(host.toLowerCase());
    await type(q('record-filter') as HTMLInputElement, 'e');
    const n = Number(/of (\d+)/.exec(q('record-search-count')!.textContent!)![1]);
    expect(n).toBeGreaterThan(2);
    await key(q('record-filter')!, 'Enter');
    expect(q('record-search-count')!.textContent).toMatch(/^2 of /);
    await act(async () => q('record-filter')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true })));
    await act(async () => q('record-filter')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true })));
    expect(q('record-search-count')!.textContent).toBe(`${n} of ${n} matches`);
  });
});

describe('a body of megabytes', () => {
  it('loads whole, folds to its start with its size, and lays out only the lines in view', async () => {
    const acc = loadRows('default', 5);
    const row = acc.rows.find((r) => r.fields.some(([k, v]) => k === 'attributes.lab.case' && v === 'megabyte-body'));
    expect(row, 'the megabyte record among the loaded rows').toBeDefined();
    publish(acc);
    await open({ rec: row!.id }, 'default');
    await click(button('Load whole'));
    await until(() => q('cut-note') === null, 'the whole body');
    const showAll = [...q('group-body')!.querySelectorAll('button')].find((b) => b.textContent?.startsWith('show all'))!;
    expect(showAll.textContent).toMatch(/lines, 1\.4 MiB\)$/);
    expect(q('group-body')!.textContent!.length).toBeLessThan(5000);
    // A long value goes through the value menu (its label is clipped), with "copy the whole value" beside it.
    expect(q('group-body')!.querySelector('[data-testid=value] button[aria-haspopup=menu]')).not.toBeNull();
    expect(button('copy the whole value')).toBeDefined();
    await click(showAll);
    expect(q('big-text')).not.toBeNull();
    expect(q('big-text')!.querySelectorAll(':scope > div > div').length).toBeLessThan(200);
    await type(q('record-filter') as HTMLInputElement, 'Frame20000.');
    await until(() => q('record-search-count')?.textContent === '1 of 1 match', 'the match deep in the body');
    // The box scrolled to the match's row (the emulation draws no rows after a scroll; the browser walk does).
    expect(q('big-text')!.scrollTop).toBeGreaterThan(20_000 * 16 - 600);
  }, 20_000);
});

describe('a JSON body as a tree', () => {
  it('shows a JSON text body as a tree, and as text on demand', async () => {
    const acc = loadRows('small');
    const body = JSON.stringify({ user: { name: 'ana', tags: ['a', 'b'] }, items: Array.from({ length: 150 }, (_, i) => i) });
    const rows = acc.rows.slice(0, 3).map((r, i) => (i === 1 ? { ...r, body, cut: undefined } : r));
    publish({ ...acc, rows });
    await open({ rec: rows[1]!.id });
    const tree = q('json-tree')!;
    expect(tree).not.toBeNull();
    expect([...tree.querySelectorAll(':scope > li')].map((li) => li.getAttribute('data-path'))).toEqual(['/user', '/items']);
    // The 150 items: the first 100 drawn, the rest on demand.
    expect(tree.textContent).toContain('Show 50 more of 150');
    await click(button('Text'));
    expect(q('json-tree')).toBeNull();
    expect(q('group-body')!.textContent).toContain('"name":"ana"');
  });
});

describe('around this record, a view over the list', () => {
  const rowsCalls = () => callsOf('rows').filter((c) => c.next === undefined) as unknown as RowsRequest[];
  const address = () => addressStore().get().address;

  it('opens in one history step on the first source, asks both sides anchored at the record, and marks it', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row: Row = acc.rows.find((r) => acc.resources[r.resource]!.some(([k]) => k === 'k8s.pod.name'))!;
    const res = acc.resources[row.resource]!;
    const pod = res.find(([k]) => k === 'k8s.pod.name')![1];
    const svc = res.find(([k]) => k === 'service.name')?.[1] ?? null;
    await open({ rec: row.id, w: 'in,level,error' });
    const before = window.history.length;
    await click(q('open-around'));
    expect(window.history.length).toBe(before + 1);
    expect({ lv: address().lv, around: address().around }).toEqual({ lv: 'around', around: `k8s.pod.name:${row.id}` });
    expect(q('around-title')!.textContent).toMatch(new RegExp(`^Lines of pod ${pod} around .*, whatever the filters$`));
    await until(() => settledSide('older') && settledSide('newer'), 'both sides');
    const where = [
      { key: 'resource.attributes.service.name', op: 'in', values: [svc] },
      { key: 'resource.attributes.k8s.pod.name', op: 'in', values: [pod] },
    ];
    // The page's own conditions are not part of it.
    expect(rowsCalls().map((c) => ({ direction: c.direction, anchor: c.anchor, where: c.query.where }))).toEqual([
      { direction: 'backward', anchor: { id: row.id }, where },
      { direction: 'forward', anchor: { id: row.id }, where },
    ]);
    await scrolled();
    const lines = [...el.querySelectorAll('[role="option"]')].map((li) => (li as HTMLElement).dataset);
    const mid = lines.findIndex((d) => d.testid === 'around-record');
    expect(lines[mid]!.id).toBe(row.id);
    const ts = lines.map((d) => BigInt(d.id!.split('.')[0]!));
    // In the list's order: newest first by default.
    expect([...ts].sort((a, b) => (a < b ? 1 : a > b ? -1 : 0))).toEqual(ts);
    // Nanoseconds only where a neighbouring line shares the millisecond, as in the list.
    const digits = [...el.querySelectorAll('[role="option"]')].map((li) => /\.(\d+)/.exec(li.querySelector('span')!.textContent!)![1]!.length);
    const ms = ts.map((t) => t / 1_000_000n);
    for (let i = 1; i < ts.length - 1; i++) expect([i, digits[i]]).toEqual([i, ms[i - 1] === ms[i] || ms[i + 1] === ms[i] ? 9 : 3]);
    // Opening it used no `record` call: the panel handed its row over.
    expect(callsOf('record')).toEqual([]);
  });

  it('opens a line in the panel, walks the lines with Previous and Next, re-centres and returns', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[5]!;
    await open({ rec: row.id });
    await click(q('open-around'));
    await until(() => settledSide('older') && settledSide('newer') && el.querySelectorAll('[role="option"]').length > 3, 'both sides');
    await scrolled();
    const line = [...el.querySelectorAll('[data-testid="around-line"]')][1] as HTMLElement;
    await click(line);
    expect({ rec: address().rec, around: address().around }).toEqual({ rec: line.dataset.id, around: `k8s.pod.name:${row.id}` });
    expect(q('around-other')).not.toBeNull();
    expect(q('record-panel')!.dataset.record).toBe(line.dataset.id);
    // Previous and Next walk the view's lines (oldest at the top).
    const ids = [...el.querySelectorAll('[role="option"]')].map((o) => (o as HTMLElement).dataset.id!);
    const at = ids.indexOf(line.dataset.id!);
    await click(button('↓ Next'));
    expect(address().rec).toBe(ids[at + 1]);
    await click(button('↑ Previous'));
    expect(address().rec).toBe(ids[at]);
    await click(q('around-recentre'));
    expect(address().around).toBe(`k8s.pod.name:${ids[at]}`);
    await until(() => settledSide('older') && settledSide('newer'), 'the new sides', 3000);
    await scrolled();
    expect((q('around-record') as HTMLElement | null)?.dataset.id).toBe(ids[at]);
    expect(q('around-other')).toBeNull();
    expect(callsOf('record')).toEqual([]);
  });

  it('registers its keys under its own scope; Enter opens the line, Escape goes back to the list', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[5]!;
    await open({ rec: row.id });
    await click(q('open-around'));
    await until(() => settledSide('older') && settledSide('newer') && el.querySelectorAll('[role="option"]').length > 3, 'both sides');
    await scrolled();
    const around = registeredShortcuts().filter((s) => s.scope === 'around');
    expect(around.map((s) => s.keys.join(' '))).toEqual(['ArrowUp ArrowDown', 'PageUp PageDown', 'Home End', 'Enter', 'Escape']);
    const ids = [...el.querySelectorAll('[role="option"]')].map((o) => (o as HTMLElement).dataset.id!);
    const at = ids.indexOf(row.id);
    await key(q('around-scroll')!, 'ArrowDown');
    await key(q('around-scroll')!, 'Enter');
    expect(address().rec).toBe(ids[at + 1]);
    await key(q('around-scroll')!, 'Escape');
    await until(() => address().lv === null, 'back to the list');
    expect(registeredShortcuts().filter((s) => s.scope === 'around')).toEqual([]);
  });

  it('goes back to the record the view is around', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[5]!;
    await open({ rec: row.id });
    await click(q('open-around'));
    await until(() => settledSide('older') && settledSide('newer') && el.querySelectorAll('[role="option"]').length > 3, 'both sides');
    await scrolled();
    await click(el.querySelector('[data-testid="around-line"]') as HTMLElement);
    await click(q('around-return'));
    expect(address().rec).toBe(row.id);
  });

  it('widens to the service, and goes back to the list as it was', async () => {
    const acc = loadRows('small');
    publish(acc);
    const row = acc.rows[0]!;
    await open({ rec: row.id });
    await click(q('open-around'));
    await click(q('around-source-service'));
    expect(address().around).toBe(`service:${row.id}`);
    expect(q('around-title')!.textContent).toMatch(/^Lines of service /);
    await until(() => el.querySelectorAll('[data-testid="around-line"]').length > 0, 'lines');
    expect(rowsCalls().at(-1)!.query.where).toHaveLength(1);
    await click(q('around-back'));
    await until(() => address().lv === null, 'back to the list');
    expect({ rec: address().rec, around: address().around }).toEqual({ rec: row.id, around: null });
  });

  it('closing the panel leaves the view; the view opens from a link with the record asked once', async () => {
    const acc = loadRows('small');
    const row = acc.rows[7]!;
    await open({ rec: row.id, lv: 'around', around: `host.name:${row.id}` });
    await until(() => q('around-title') !== null, 'the view');
    expect(q('around-title')!.textContent).toMatch(/^Lines of host /);
    await until(() => settledSide('older'), 'the older side');
    // One `record` call: the panel shows the view's answer for the same record.
    expect(callsOf('record').map((c) => c.id)).toEqual([row.id]);
    await until(() => q('record-actions') !== null, 'the panel shows the record');
    expect(callsOf('record')).toHaveLength(1);
    await click(button('Close'));
    expect({ rec: address().rec, lv: address().lv }).toEqual({ rec: null, lv: 'around' });
    expect(q('around-title')).not.toBeNull();
  });

  it('says when the record the view is around no longer exists', async () => {
    const gone = `${BigInt(NOW_S - 90 * 86400) * 1_000_000_000n}.0.0`;
    await open({ lv: 'around', around: `service:${gone}` });
    await until(() => q('around')?.textContent?.includes('no longer exists') ?? false, 'gone');
    await click(button('← Back to the list'));
    expect(address().lv).toBeNull();
  });
});
