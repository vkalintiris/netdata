// @vitest-environment jsdom
// The fields panel in a DOM emulation, with the fake plugin answering through the page's client (as the
// page test does), or a scripted transport where the fake cannot produce a case.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, describe, expect, it, onTestFinished } from 'vitest';
import type { Transport } from '../../api/client';
import { configureClient, transportWith } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { Condition, FieldInfo, FieldsRequest, RowsAnswer, StatsRequest, ValuesAnswer } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { FAKE_HEADERS } from '../../fake/headers';
import { handle, truth } from '../../fake/plugin';
import { onOpenConditionBuilder } from '../../state/actions';
import { encodeCondition } from '../../state/address';
import { FieldNamesProvider } from '../../state/fieldnames';
import { queryOf } from '../../state/query';
import { rowsStore } from '../../state/rows';
import { StatsProvider } from '../../state/stats';
import { addressStore } from '../../state/store';
import { FieldsPanel } from './FieldsPanel';
import { liveFreeze as fieldsFreeze } from '../../state/live';
import { percent } from './model';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const CTX = { scenario: 'default' as const, seed: 1, nowMs: NOW };

const calls: { body: Record<string, unknown>; signal: AbortSignal | null | undefined }[] = [];

beforeAll(() => {
  configureClient({
    drift: 'throw',
    fetch: async (_url, init) => {
      const h = new Headers(init?.headers);
      const body = JSON.parse(String(init?.body));
      calls.push({ body, signal: init?.signal });
      const reply = handle(body, { ...CTX, nowMs: Number(h.get(FAKE_HEADERS.now) ?? NOW) });
      await new Promise((r) => setTimeout(r, 2));
      if (init?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  });
});
afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

let root: Root | null = null;
let el: HTMLElement;

const fakeTransport = transportWith({ [FAKE_HEADERS.scenario]: 'default', [FAKE_HEADERS.seed]: '1', [FAKE_HEADERS.now]: String(NOW) });

async function open(params: Record<string, string | string[]>, transport: Transport = fakeTransport) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW) });
  for (const [k, v] of Object.entries(params)) for (const x of Array.isArray(v) ? v : [v]) sp.append(k, x);
  window.history.replaceState(null, '', `/?${sp}`);
  addressStore();
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport, cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <TooltipProvider>
        <PartsEnvProvider env={env}>
          <StatsProvider>
            <FieldNamesProvider>
              <div style={{ overflowY: 'auto', height: 600 }} data-testid="scroller">
                <FieldsPanel />
              </div>
            </FieldNamesProvider>
          </StatsProvider>
        </PartsEnvProvider>
      </TooltipProvider>,
    ),
  );
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  calls.length = 0;
  rowsStore().clear();
  localStorage.removeItem('otel-logs-lab.fields.view');
  fieldsFreeze.set(null);
});

const all = (sel: string) => [...el.querySelectorAll(sel)] as HTMLElement[];
const q = (sel: string) => el.querySelector(sel) as HTMLElement | null;
const opened = (key: string) => q(`[data-testid="opened-values"][data-key="${key}"]`);
const firsts = (op: string) => calls.filter((c) => c.body.op === op && c.body.next === undefined && !c.signal?.aborted);

async function until(cond: () => boolean, what: string, ms = 10_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 10)));
  }
}

const settled = (key: string) => () => {
  const s = opened(key)?.querySelector('[data-testid="values-state"]') as HTMLElement | null;
  return s?.dataset.state === 'complete' || s?.dataset.state === 'incomplete';
};

function publishRows(n = 200) {
  const { window: w, address } = addressStore().get();
  const answer = JSON.parse(handle({ op: 'rows', query: queryOf(address, w), limit: n, direction: 'backward' }, CTX).body as string) as RowsAnswer;
  act(() => rowsStore().publish('k', answer.rows.map((row) => ({ row, resource: answer.resources[row.resource]!, scope: answer.scopes[row.scope]! }))));
  return answer.rows.length;
}

async function type(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

/** The DOM emulation has no layout: give the scroller a size, so the virtual list draws rows. */
function giveLayout() {
  const h = Object.getOwnPropertyDescriptor(Element.prototype, 'clientHeight')!;
  const w = Object.getOwnPropertyDescriptor(Element.prototype, 'clientWidth')!;
  Object.defineProperty(Element.prototype, 'clientHeight', { configurable: true, get: () => 384 });
  Object.defineProperty(Element.prototype, 'clientWidth', { configurable: true, get: () => 280 });
  onTestFinished(() => {
    Object.defineProperty(Element.prototype, 'clientHeight', h);
    Object.defineProperty(Element.prototype, 'clientWidth', w);
  });
}

const click = (b: HTMLElement) => act(async () => b.click());

describe('the fields panel', () => {
  it('pins level, the service and the names the range has, and asks nothing while no field is open', async () => {
    await open({});
    const n = publishRows();
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    const pinned = all('[data-testid="pinned-section"] [data-testid="field-row"]').map((r) => r.dataset.path);
    expect(pinned.slice(0, 3)).toEqual(['level', 'resource.attributes.service.name', 'resource.attributes.host.name']);
    expect(q('[data-testid="loaded-section"] h2')!.textContent).toBe(`Fields of the ${n} loaded rows`);
    expect(calls).toEqual([]);
    // A pinned field is not listed again below.
    expect(q('[data-testid="loaded-section"] [data-path="level"]')).toBeNull();
    expect(q('[data-testid="loaded-section"] [data-path="resource.attributes.service.name"]')).toBeNull();
    // level says what it is derived from.
    expect(q('[data-testid="pinned-section"] [data-path="level"] [data-testid="field-note"]')!.textContent).toBe(
      'derived: from the severity number, else the severity text',
    );
  });

  it("pins a first field of the user's next to the defaults the range has", async () => {
    await open({});
    publishRows();
    const pin = q('[data-testid="loaded-section"] [data-path="attributes.http.route"] button[aria-pressed]')!;
    await click(pin);
    const shown = all('[data-testid="pinned-section"] [data-testid="field-row"]').map((r) => r.dataset.path);
    expect(addressStore().get().address.pin).toEqual(shown);
    expect(shown.at(-1)).toBe('attributes.http.route');
    expect(q('[data-testid="pins-absent"]')).toBeNull();
  });

  it('switches at the top between the fields of the loaded rows and all fields of the range, and keeps the choice', async () => {
    giveLayout();
    await open({});
    publishRows();
    expect([q('[data-testid="loaded-section"]') !== null, q('[data-testid="all-section"]')]).toEqual([true, null]);
    expect(firsts('fields')).toEqual([]);
    await click(q('[data-testid="fields-view"] button:last-child')!);
    expect([q('[data-testid="loaded-section"]'), q('[data-testid="all-section"]') !== null]).toEqual([null, true]);
    await until(() => firsts('fields').length === 1, 'the names asked');
    await act(async () => root?.unmount());
    el.remove();
    await open({});
    expect(q('[data-testid="fields-view"] button:last-child')!.getAttribute('aria-pressed')).toBe('true');
    expect(q('[data-testid="all-section"]')).not.toBeNull();
  });

  it('says what the services count of the service name means, when it is listed', async () => {
    giveLayout();
    await open({ pin: 'level' });
    await click(q('[data-testid="fields-view"] button:last-child')!);
    await until(() => !!q('[data-testid="all-fields-list"] [data-path="resource.attributes.service.name"]'), 'the names');
    const info = q('[data-testid="all-fields-list"] [data-path="resource.attributes.service.name"] [data-testid="services-mark"]')!;
    expect(info.getAttribute('aria-label')).toMatch(/^(one service sends records without a service name|every one of the 36 services sends a name)$/);
  });

  it('names the services that carry a field when its services mark is hovered or focused', async () => {
    giveLayout();
    await open({});
    await click(q('[data-testid="fields-view"] button:last-child')!);
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'request.id');
    const mark = () => q('[data-testid="all-fields-list"] [data-path="attributes.request.id"] [data-testid="services-mark"]');
    await until(() => !!mark(), 'the field');
    expect(mark()!.textContent).toBe('2/36');
    const before = firsts('stats').length;
    await act(async () => mark()!.focus());
    await until(() => /services: [^(]+$/.test(mark()!.getAttribute('aria-label') ?? ''), 'the services');
    const asked = firsts('stats').slice(before);
    expect(asked.map((c) => [(c.body.values as { key: string }[]).map((v) => v.key), (c.body.query as { where: unknown[] }).where])).toEqual([
      [['resource.attributes.service.name'], [{ key: 'attributes.request.id', op: 'not_in', values: [null] }]],
    ]);
    expect(mark()!.getAttribute('aria-label')).toMatch(/^in 2 of 36 services: (frontend, gateway|gateway, frontend)$/);
  });

  it("asks the query bar's builder for a field", async () => {
    await open({});
    publishRows();
    const asked: string[] = [];
    const off = onOpenConditionBuilder((k) => asked.push(k));
    onTestFinished(off);
    await click(q('[data-testid="loaded-section"] [data-path="attributes.http.route"] button[aria-label="Add a condition on http.route"]')!);
    expect(asked).toEqual(['attributes.http.route']);
  });

  it('counts opened fields in one stats request, exactly, and a field opened later alone', async () => {
    const keys = ['level', 'resource.attributes.service.name'];
    await open({ open: keys });
    await until(() => keys.every((k) => settled(k)()), 'the counts');
    expect(firsts('stats').map((c) => (c.body.values as { key: string }[]).map((v) => v.key))).toEqual([keys]);

    const { window: w, address } = addressStore().get();
    const t = truth(CTX, { op: 'stats', query: queryOf(address, w), values: keys.map((key) => ({ key })) });
    const service = t.values!.find((v) => v.key === 'resource.attributes.service.name') as Extract<ValuesAnswer, { countable: true }>;
    const rows = all('[data-key="resource.attributes.service.name"] [data-testid="value-row"]');
    const [top] = service.values;
    expect(rows[0]!.textContent).toContain(top![0]!);
    expect(rows[0]!.textContent).toContain(top![1].toLocaleString('en-US'));
    const carrying = service.matches - service.null;
    expect(opened('resource.attributes.service.name')!.querySelector('[data-testid="presence"]')!.textContent).toBe(
      `In ${carrying.toLocaleString('en-US')} of ${service.matches.toLocaleString('en-US')} matching records (${percent(carrying, service.matches)}).`,
    );

    publishRows();
    const route = q('[data-testid="loaded-section"] [data-path="attributes.http.route"] button[aria-expanded]')!;
    await click(route);
    expect(addressStore().get().address.open).toEqual([...keys, 'attributes.http.route']);
    await until(settled('attributes.http.route'), 'the late field');
    // Its values show where it was opened, not at the top.
    expect(q('[data-testid="loaded-section"] [data-testid="opened-values"][data-key="attributes.http.route"]')).not.toBeNull();
    expect(q('[data-testid="pinned-section"] [data-key="attributes.http.route"]')).toBeNull();
    expect(firsts('stats').map((c) => (c.body.values as { key: string }[]).map((v) => v.key))).toEqual([keys, ['attributes.http.route']]);
  });

  it('notes the own filter and marks the selected values', async () => {
    const w: Condition = { key: 'level', op: 'in', values: ['error'] };
    await open({ open: 'level', w: encodeCondition(w) });
    await until(settled('level'), 'the counts');
    expect(opened('level')!.querySelector('[data-testid="own-filter-note"]')!.textContent).toBe('Counts ignore the filter on this field.');
    const selected = all('[data-key="level"] [data-testid="value-row"]').filter((r) => r.dataset.selected === 'included');
    expect(selected.map((r) => r.textContent)).toEqual([expect.stringContaining('error')]);
    // Counts leave out the field's own condition, so other levels stay visible.
    expect(all('[data-key="level"] [data-testid="value-row"]').length).toBeGreaterThan(2);
  });

  it('offers a value search and the loaded rows for a field that cannot be counted', async () => {
    // Only the busy services carry `request.id`; over all services it is counted, mostly as "no value".
    await open({ open: 'attributes.request.id', w: encodeCondition({ key: 'resource.attributes.service.name', op: 'in', values: ['frontend'] }) });
    const n = publishRows();
    await until(() => !!q('[data-testid="distinct-at-least"]'), 'the uncountable answer');
    expect(q('[data-testid="distinct-at-least"]')!.textContent).toMatch(/^Cannot be counted: the [\d,]+ matching records hold at least [\d,]+ distinct values\.$/);
    // Said once, not again as an issue.
    expect(opened('attributes.request.id')!.querySelector('[aria-label="Issues"]')?.textContent ?? '').not.toMatch(/request\.id/);
    expect(q('[data-testid="loaded-distribution"]')!.textContent).toContain(`Among the ${n} loaded rows (not the whole range)`);

    const input = q('[data-testid="value-search"] input') as HTMLInputElement;
    await type(input, 'a');
    await type(input, 'ab');
    await until(() => q('[data-testid="suggest-state"]') !== null, 'the search');
    await act(async () => new Promise((r) => setTimeout(r, 400)));
    // Debounced: one request, with the last term.
    expect(firsts('suggest').map((c) => c.body.term)).toEqual(['ab']);
  });

  it('asks the names of the range only when their section is shown, and groups and searches them', async () => {
    giveLayout();
    await open({});
    await act(async () => new Promise((r) => setTimeout(r, 50)));
    expect(firsts('fields')).toEqual([]);
    await click(q('[data-testid="fields-view"] button:last-child')!);
    await until(() => (q('[data-testid="all-fields-summary"]')?.textContent ?? '') !== '', 'the names');
    expect(firsts('fields').length).toBe(1);
    expect(q('[data-testid="all-fields-summary"]')!.textContent).toMatch(/^[\d,]+ fields in the files of 36 services; ordered by how many services carry them\. Pinned fields are listed above\.$/);
    const groups = all('[data-testid="all-fields-list"] button[title]').map((b) => b.textContent);
    expect(groups[0]).toMatch(/^▾Resource · \d+$/);

    // The arrow keys move through the rows of the virtual list.
    const first = q('[data-testid="all-fields-list"] [data-row-index="0"]')!;
    act(() => first.focus());
    await act(async () => first.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })));
    expect((document.activeElement as HTMLElement).dataset.rowIndex).toBe('1');
    await act(async () => document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true })));
    expect((document.activeElement as HTMLElement).dataset.rowIndex).toBe('0');
    // A group folds from the keyboard too.
    await click(first);
    expect(all('[data-testid="all-fields-list"] button[title]')[0]!.getAttribute('aria-expanded')).toBe('false');
    await click(all('[data-testid="all-fields-list"] button[title]')[0]!);

    // One scroll area: the list has no scroller of its own.
    const list = q('[data-testid="all-fields-list"]')!;
    expect(list.style.height).toBe('');
    expect(list.className).not.toMatch(/overflow/);

    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'http.route');
    await act(async () => new Promise((r) => setTimeout(r, 20)));
    expect(all('[data-testid="all-fields-list"] [data-testid="field-row"]').map((r) => r.dataset.path)).toEqual(['attributes.http.route']);
    // Local search: no new request.
    expect(firsts('fields').length).toBe(1);
  });

  it('holds the counts in live mode and counts the opened fields again on refresh, nothing else', async () => {
    await open({ open: 'level' });
    await until(settled('level'), 'the counts');
    act(() => fieldsFreeze.set(NOW));
    expect(q('[data-testid="frozen-line"]')!.textContent).toBe('Counts held while live; rows keep arriving.Refresh counts');
    expect(q('[data-testid="presence"]')!.textContent).toMatch(/^In [\d,]+ of [\d,]+ records that matched from \d\d:\d\d:\d\d to \d\d:\d\d:\d\d \(\d+%\)\.$/);
    const before = addressStore().get().window;
    const valuesAsked = () => firsts('stats').filter((c) => c.body.values);
    expect(valuesAsked().length).toBe(1);

    await click([...el.querySelectorAll('button')].find((b) => b.textContent === 'Refresh counts')!);
    await until(() => valuesAsked().length === 2, 'the refresh');
    // Only the opened field, over the question's window (no head was slid here); the page's window stays.
    expect(valuesAsked()[1]!.body).toMatchObject({ values: [{ key: 'level' }] });
    expect(valuesAsked()[1]!.body.timeline).toBeUndefined();
    expect(addressStore().get().window).toBe(before);
    await until(settled('level'), 'the refreshed counts');
    expect(opened('level')!.querySelector('[data-testid="value-row"]')).not.toBeNull();
  });

  it('shows the counted parts and the search when a field is countable only in some parts', async () => {
    const key = 'attributes.user.id';
    const scripted: Transport = async (op, request) => {
      if (op !== 'stats') throw new Error(`unexpected ${op}`);
      const r = request as StatsRequest;
      const { before } = r.query;
      // The page's total, when asked, agrees with the field's own total.
      const timeline = r.timeline ? { timeline: { ...r.timeline, buckets: r.next ? [] : [{ start: r.query.after, end: before, count: 20 }] } } : {};
      // The first part counts 10 records and could not count 4 more; the second could count none of its 6.
      const uncounted = (records: number) => [{ kind: 'uncounted', section: 'values', key, records, files: 1 }];
      if (!r.next)
        return {
          ...timeline,
          values: [{ key, countable: true, matches: 14, null: 2, values: [['u1', 5], ['u2', 3]], truncated: true }],
          status: { complete: false, covered: { after: before - 100, before }, next: { p: 2 }, settled_before: 0, issues: uncounted(4) },
        } as never;
      return {
        ...timeline,
        values: [{ key, countable: false, distinct_at_least: 5000 }],
        status: { complete: true, covered: { after: r.query.after, before: before - 100 }, settled_before: 0, issues: uncounted(6) },
      } as never;
    };
    await open({ open: key }, scripted);
    await until(() => !!q('[data-testid="partial-note"]') && settled(key)(), 'both parts');
    // 20 matching records: 2 without the field, 10 not counted, so 8 are known to carry it.
    expect(q('[data-testid="presence"]')!.textContent).toBe('In at least 8 of 20 matching records (40%); for 10 of them it is not known.');
    expect(q('[data-testid="truncated-note"]')).not.toBeNull();
    expect(q('[data-testid="partial-note"]')!.textContent).toBe(
      'Incomplete: 10 of 20 records could not be counted by value: the field has too many values in some files (at least 5,000 distinct values).',
    );
    // The uncounted records are said once, in the note, not again as an issue.
    expect(q('[data-testid="values-state"] [aria-label="Issues"]')).toBeNull();
    expect(q('[data-testid="value-search"]')).not.toBeNull();
    expect(all('[data-testid="value-row"]').map((r) => r.textContent)).toEqual(['u15', 'u23', 'no value2']);
  });
});

describe('names the shared answer does not hold', () => {
  const info = (key: string): FieldInfo => ({ key, kinds: ['str'], class: 'low', services: 1 });
  const listed = ['attributes.http.route', 'body.commit.record.name'].map(info);
  const missed = info('body.commit.record.content.items[].text');

  it('says the list misses names, and a typed term asks the plugin, which finds them', async () => {
    giveLayout();
    const asked: FieldsRequest[] = [];
    const scripted: Transport = async (op, request, signal) => {
      if (op !== 'fields') return fakeTransport(op, request, signal);
      const r = request as FieldsRequest;
      asked.push(r);
      const status = { complete: true, covered: { after: r.after, before: r.before }, settled_before: 0, searched: [], issues: [] };
      if (r.term === undefined) return { fields: listed, services: 1, matched: 30_000, truncated: true, status } as never;
      const fields = [...listed, missed].filter((f) => f.key.includes(r.term!));
      return { fields, services: 1, matched: fields.length, truncated: false, status } as never;
    };
    await open({}, scripted);
    await click(q('[data-testid="fields-view"] button:last-child')!);
    await until(() => q('[data-testid="names-truncated"]') !== null, 'the names');
    expect(q('[data-testid="names-truncated"]')!.textContent).toBe(
      'Not every name is listed: some files hold more names than one answer gives (20,000), or names too long to list. Type part of a name above to search them all.',
    );
    // A cut list is not said to be "complete" beside it.
    expect(q('[data-testid="names-state"]')?.textContent ?? '').not.toContain('complete');
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'record');
    await until(() => q('[data-testid="names-truncated"]')!.textContent === 'Every name was searched for “record”.', 'the search');
    expect(asked.filter((r) => r.term !== undefined).map((r) => [r.term, r.limit])).toEqual([['record', 1000]]);
    expect(all('[data-testid="all-fields-list"] [data-testid="field-row"]').map((r) => r.dataset.path)).toEqual([
      'body.commit.record.name',
      'body.commit.record.content.items[].text',
    ]);
  });

  it('asks the plugin nothing when the shared answer holds every name', async () => {
    giveLayout();
    await open({});
    await click(q('[data-testid="fields-view"] button:last-child')!);
    await until(() => (q('[data-testid="all-fields-summary"]')?.textContent ?? '') !== '', 'the names');
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'http');
    await act(async () => new Promise((r) => setTimeout(r, 30)));
    expect(firsts('fields').map((c) => c.body.term)).toEqual([undefined]);
    expect(q('[data-testid="names-truncated"]')).toBeNull();
  });
});

describe('pinned fields under the filter', () => {
  it('obey it while one is typed, and say when none matches', async () => {
    await open({ pin: ['level', 'resource.attributes.service.name'] });
    publishRows();
    const pinnedPaths = () => all('[data-testid="pinned-section"] [data-testid="field-row"]').map((r) => r.dataset.path);
    await until(() => pinnedPaths().length === 2, 'the pinned fields');
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'service');
    expect(pinnedPaths()).toEqual(['resource.attributes.service.name']);
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, 'no-such-name');
    expect(pinnedPaths()).toEqual([]);
    expect(q('[data-testid="pins-filtered"]')!.textContent).toBe('No pinned field matches “no-such-name”.');
    await type(q('[data-testid="fields-filter"]') as HTMLInputElement, '');
    expect(pinnedPaths()).toEqual(['level', 'resource.attributes.service.name']);
  });
});

describe('file issues under an opened field', () => {
  it('are not repeated when the chart’s line says them already, and shown when they differ', async () => {
    const key = 'level';
    // Files that could not be read: in the request with the total (what the chart's line says), two; in a
    // field's request of its own, three.
    const scripted: Transport = async (op, request) => {
      if (op !== 'stats') throw new Error(`unexpected ${op}`);
      const r = request as StatsRequest;
      const { after, before } = r.query;
      const timeline = r.timeline ? { timeline: { ...r.timeline, buckets: [{ start: after, end: before, count: 20 }] } } : {};
      const values = (r.values ?? []).map((v) => ({ key: v.key, countable: true, matches: 20, null: 0, values: [['info', 20]], truncated: false }));
      const files = r.timeline ? 2 : 3;
      return { ...timeline, values, status: { complete: true, covered: { after, before }, settled_before: 0, issues: [{ kind: 'source_failed', files }] } } as never;
    };
    await open({ open: key }, scripted);
    await until(settled(key), 'the counts');
    expect(opened(key)!.querySelector('[aria-label="Issues"]')).toBeNull();

    // A field opened later asks in a request of its own, whose issue differs: it is said under that field.
    await act(async () => addressStore().set('fields', { open: [key, 'attributes.http.method'] }));
    await until(settled('attributes.http.method'), 'the second field');
    expect(opened('attributes.http.method')!.querySelector('[aria-label="Issues"]')!.textContent).toBe('In the counted range: 3 files could not be read');
    expect(opened(key)!.querySelector('[aria-label="Issues"]')).toBeNull();
  });
});
