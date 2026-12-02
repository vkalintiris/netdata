// @vitest-environment jsdom
// The list in a DOM emulation with the fake plugin answering in-process. The emulation has no layout, so
// the view's size, the rows' heights and the scroll position are given to the virtualizer by the test.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { ApiError, type Transport } from '../../api/client';
import { PartsEnvProvider } from '../../api/useParts';
import { SettledCache } from '../../api/parts';
import { validateAnswer } from '../../api/validate';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { handle, type FakeContext } from '../../fake/plugin';
import { rowsStore } from '../../state/rows';
import { openListAt } from '../../state/actions';
import { outcomeStore } from '../../state/outcome';
import { addressStore } from '../../state/store';
import { List } from './List';
import { listHandle } from './controller';
import { messageText, pairsOf } from '../../lib/row';
import { pairsWithin } from './text';
import { densityStore } from '../page/density';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const ROW = 24;

let ctx: FakeContext = { scenario: 'default', seed: 1, nowMs: NOW };
let delayMs = 0;
const sent: { op: string; body: Record<string, unknown> }[] = [];

const transport: Transport = async (op, request, signal) => {
  sent.push({ op, body: request as unknown as Record<string, unknown> });
  if (delayMs > 0) await new Promise((r) => setTimeout(r, delayMs));
  if (signal.aborted) throw new ApiError({ kind: 'aborted' });
  const r = handle(request, ctx);
  if (r.status === 400) throw new ApiError({ kind: 'rejected', error: JSON.parse(r.body).error });
  if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
  const body = JSON.parse(r.body);
  const problems = validateAnswer(op, body);
  if (problems.length > 0) throw new ApiError({ kind: 'drift', problems });
  return body;
};

/** The scroll position the test sets; the virtualizer reads it through `observeElementOffset`. */
let setOffset: ((offset: number, scrolling: boolean) => void) | null = null;
const scrolledTo: number[] = [];

const virtual = {
  observeElementRect: (_: unknown, cb: (r: { width: number; height: number }) => void) => {
    cb({ width: 1200, height: VIEW });
    return () => {};
  },
  observeElementOffset: (_: unknown, cb: (offset: number, scrolling: boolean) => void) => {
    setOffset = cb;
    cb(0, false);
    return () => {};
  },
  scrollToFn: (offset: number) => {
    scrolledTo.push(offset);
    if (snap) scroller().scrollTop = offset;
    else setOffset?.(offset, false);
  },
  measureElement: () => ROW,
};

// The scroller's extent, which the virtualizer clamps its writes to: the sizer's height and the view.
const VIEW = 20 * ROW;
Object.defineProperty(HTMLElement.prototype, 'scrollHeight', {
  configurable: true,
  get(this: HTMLElement) {
    if (this.dataset.testid !== 'list-scroller') return 0;
    const sizer = this.querySelector<HTMLElement>(':scope > div[style]');
    return sizer ? parseFloat(sizer.style.height) || 0 : 0;
  },
});
/**
 * A browser at a fractional device pixel ratio: a write to the scroller's `scrollTop` lands on a whole device
 * pixel. As in Chrome, the scroll is reported later, as a `scroll` event while scrolling and again once it
 * rests (which the virtualizer takes as the element's own position). Off (`null`) by default.
 */
let snap: { dpr: number; st: number } | null = null;
Object.defineProperty(HTMLElement.prototype, 'scrollTop', {
  configurable: true,
  get(this: HTMLElement) {
    return snap && this.dataset.testid === 'list-scroller' ? snap.st : 0;
  },
  set(this: HTMLElement, v: number) {
    if (!snap || this.dataset.testid !== 'list-scroller') return;
    const max = Math.max(0, this.scrollHeight - this.clientHeight);
    const st = Math.round(Math.min(max, Math.max(0, v)) * snap.dpr) / snap.dpr;
    snap.st = st;
    setTimeout(() => {
      if (snap?.st !== st) return;
      setOffset?.(st, true);
      this.dispatchEvent(new Event('scroll'));
      setTimeout(() => {
        if (snap?.st === st) setOffset?.(st, false);
      }, 2);
    }, 0);
  },
});
Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
  configurable: true,
  get(this: HTMLElement) {
    return this.dataset.testid === 'list-scroller' ? VIEW : 0;
  },
});

let root: Root | null = null;
let el: HTMLElement;

async function open(params: Record<string, string>) {
  const sp = new URLSearchParams({ v: '1', fakenow: String(NOW), ...params });
  window.history.replaceState(null, '', `/?${sp}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport, cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <PartsEnvProvider env={env}>
        <TooltipProvider>
          <List virtual={virtual as never} />
        </TooltipProvider>
      </PartsEnvProvider>,
    ),
  );
}

beforeEach(() => {
  snap = null;
  ctx = { scenario: 'default', seed: 1, nowMs: NOW };
  delayMs = 0;
  sent.length = 0;
  scrolledTo.length = 0;
});

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
});

const $ = <T extends Element = HTMLElement>(sel: string) => el.querySelector<T>(sel);
const $$ = (sel: string) => [...el.querySelectorAll<HTMLElement>(sel)];
const scroller = () => $('[data-testid="list-scroller"]')!;

async function until(cond: () => boolean, what: string, ms = 4000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await act(async () => new Promise((r) => setTimeout(r, 5)));
  }
}

const loaded = () => rowsStore().get().rows;

describe('the lines', () => {
  it('show time, level, service and message or pairs, and nanoseconds where a millisecond is shared', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length > 0, 'rows');
    // The virtual list draws what fits the view and a margin, not every row loaded.
    const drawn = $$('[data-row-id]');
    expect(loaded().length).toBe(200);
    expect(drawn.length).toBeLessThan(60);
    const first = drawn[0]!;
    const lr = loaded()[0]!;
    expect(first.dataset.rowId).toBe(lr.row.id);
    expect(first.querySelector('[data-path="resource.attributes.service.name"]')!.textContent).toBe(
      lr.resource.find(([k]) => k === 'service.name')?.[1] ?? '(no service)',
    );
    expect(first.querySelector('[data-level]')).not.toBeNull();

    // Pairs: a record without a text message shows its body's leaves, then its attributes.
    const i = loaded().findIndex((r, k) => k < 30 && r.row.body === undefined && r.row.fields.some(([f]) => f.startsWith('body.')));
    if (i >= 0) {
      const keys = [...$$('[data-row-id]')[i]!.querySelectorAll<HTMLElement>('[data-path]')].map((x) => x.dataset.path!).slice(2);
      const firstAttr = keys.findIndex((k) => k.startsWith('attributes.'));
      const lastBody = keys.map((k) => k.startsWith('body.')).lastIndexOf(true);
      expect(lastBody).toBeGreaterThanOrEqual(0);
      if (firstAttr >= 0) expect(lastBody).toBeLessThan(firstAttr);
    }

    // Nine digits after the second exactly where a neighbour shares the millisecond.
    const rows = loaded();
    const ms = (k: number) => rows[k] && BigInt(rows[k].row.t) / 1_000_000n;
    for (let k = 0; k < drawn.length; k++) {
      const shared = ms(k) === ms(k - 1) || ms(k) === ms(k + 1);
      const text = drawn[k]!.querySelector('[data-time]')!.textContent!;
      expect(text, `row ${k}`).toMatch(shared ? /\.\d{9}$/ : /\.\d{3}$/);
    }
  });

  it('mark a row whose time is not its own', async () => {
    await open({ range: '6h' });
    await until(() => loaded().length > 0, 'rows');
    const k = loaded().findIndex((r) => r.row.t_source !== 'record');
    expect(k).toBeGreaterThanOrEqual(0);
    await act(async () => setOffset!(Math.max(0, k - 2) * ROW, false));
    const row = $(`[data-row-id="${loaded()[k]!.row.id}"]`)!;
    expect(row.querySelector('[data-tsource]')!.textContent).toMatch(/^o/);
  });

  it('of wide records draw only what fits, not hundreds of values', async () => {
    ctx = { ...ctx, scenario: 'wide' };
    await open({ range: '6h' });
    await until(() => loaded().length > 0, 'rows');
    const wide = loaded().findIndex((r, k) => k < 20 && r.row.fields.length > 200);
    expect(wide).toBeGreaterThanOrEqual(0);
    const row = $(`[data-row-id="${loaded()[wide]!.row.id}"]`)!;
    // Level, service and the message; the hundreds of attributes are in the record.
    expect(row.querySelectorAll('[data-path]').length).toBe(3);
    // Without a text message, the pairs stop where the line ends.
    const lr = loaded()[wide]!;
    const asPairs = { ...lr, row: { ...lr.row, body: undefined } };
    expect(pairsWithin(pairsOf(asPairs.row), 300).shown.length).toBeLessThan(40);
  });

  it('highlight the free text', async () => {
    await open({ range: '6h', q: 'timeout' });
    await until(() => loaded().length > 0, 'rows');
    const marks = $$('mark').map((m) => m.textContent!.toLowerCase());
    expect(marks.length).toBeGreaterThan(0);
    expect(new Set(marks)).toEqual(new Set(['timeout']));
  });
});

describe('the table', () => {
  it('shows the chosen columns, a cell per path', async () => {
    await open({ range: '1h', view: 'table', cols: 'resource.attributes.host.name' });
    await until(() => loaded().length > 0, 'rows');
    expect($$('[role="columnheader"]').map((h) => h.querySelector('[data-truncate]')?.textContent ?? h.textContent)).toEqual(['time', 'host.name']);
    const lr = loaded()[0]!;
    const cell = $(`[data-row-id="${lr.row.id}"] [data-path="resource.attributes.host.name"]`)!;
    expect(cell.textContent).toBe(lr.resource.find(([k]) => k === 'host.name')?.[1] ?? 'no value');
  });
});

describe('the table, its message column', () => {
  it('shows the message by the list rule: a map body msg leaf, else its pairs, never "no value"', async () => {
    await open({ range: '6h', view: 'table' });
    await until(() => loaded().length > 0, 'rows');
    expect($$('[role="columnheader"]').map((h) => h.querySelector('[data-truncate]')?.textContent ?? h.textContent)).toEqual(['time', 'level', 'service.name', 'message']);
    const withMsg = loaded().find((r) => r.row.body === undefined && r.row.fields.some(([k]) => k === 'body.msg'));
    const pairsOnly = loaded().find((r) => r.row.body === undefined && r.row.fields.some(([k]) => k === 'body.summary'));
    expect(withMsg && pairsOnly).toBeTruthy();
    const msg = withMsg!.row.fields.find(([k]) => k === 'body.msg')![1];
    expect($(`[data-row-id="${withMsg!.row.id}"] [data-path="body.msg"]`)!.textContent).toBe(msg);
    const cells = $(`[data-row-id="${pairsOnly!.row.id}"]`)!;
    expect(cells.textContent).not.toContain('no value');
    expect(cells.querySelector('[data-path="body.summary"]')).not.toBeNull();
  });
});

describe('loading', () => {
  it('asks the next page by more() near the end, and publishes the rows in page order', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'the first page');
    expect(rowsStore().get().key).toMatch(/^list:/);
    await act(async () => setOffset!(160 * ROW, false));
    await until(() => loaded().length === 400, 'the second page');
    const rows = sent.filter((s) => s.op === 'rows').map((s) => s.body);
    // The second page continues the same question: no anchor, a continuation.
    expect(rows.at(-1)).toMatchObject({ direction: 'backward', next: expect.any(Object) });
    expect(rows.at(-1)!.anchor).toBeUndefined();
    const ts = loaded().map((r) => BigInt(r.row.t));
    for (let k = 1; k < ts.length; k++) expect(ts[k]! <= ts[k - 1]!).toBe(true);
  });

  it('opens at an instant and keeps that row at the top while rows load above it', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'the first page');
    const target = loaded()[120]!;
    await act(async () => root!.unmount());
    el.remove();
    scrolledTo.length = 0;
    await open({ range: '1h', anchor: `t:${target.row.t}` });
    await until(() => loaded().length > 300, 'both sides');
    const at = loaded().findIndex((r) => r.row.t === target.row.t);
    expect(at).toBeGreaterThan(50);
    // The rows added above were made up for by moving the view down by their height.
    expect(scrolledTo.at(-1)).toBe(at * ROW);
    // The rows of that instant are held once.
    expect(new Set(loaded().map((r) => r.row.id)).size).toBe(loaded().length);
  });

  it('says how far a rare search got, with stop', async () => {
    delayMs = 20;
    await open({ range: '72h', q: 'out of memory: killing worker 999' });
    await until(() => /Searched back to/.test($('[data-testid="list-edge-bottom"]')?.textContent ?? ''), 'the search line');
    const line = $('[data-testid="list-edge-bottom"]')!;
    expect(line.textContent).toMatch(/Searched back to .+ UTC[+-]\d\d:\d\d, \d+ found/);
    const stop = [...line.querySelectorAll('button')].find((b) => b.textContent === 'Stop')!;
    await act(async () => stop.click());
    await until(() => /^Stopped: searched back to/.test($('[data-testid="list-edge-bottom"]')?.textContent ?? ''), 'stopped');
    expect([...$('[data-testid="list-edge-bottom"]')!.querySelectorAll('button')].map((b) => b.textContent)).toEqual(['Continue']);
  });

  it('offers "Search all fields" when a body search ends or pauses with nothing found; one history step', async () => {
    await open({ range: '1h', q: 'no such text anywhere zq' });
    await until(() => $('[data-testid="list-search-all"]') !== null, 'the offer');
    expect($('[data-testid="list-search-all"]')!.textContent).toBe('The text was searched in the body only.Search all fields');
    const before = window.history.length;
    await act(async () => $('[data-testid="list-search-all"] button')!.click());
    expect(addressStore().get().address.qs).toBe('all');
    expect(window.history.length).toBe(before + 1);
    await until(() => $('[data-testid="list-edge-bottom"]')?.dataset.state !== 'loading', 'the new search');
    await until(() => loaded().length > 0 || /No records match/.test(scroller().textContent ?? ''), 'the all-fields answer');
    // Already over all fields: nothing to offer.
    expect($('[data-testid="list-search-all"]')).toBeNull();
  });

  it('a body search with little left at the 20-second mark goes on by itself, and offers "Search all fields" when nothing is found', async () => {
    // 90 of the 95 days of `long` take a little over 20 s of server time: the mark is passed with under five
    // seconds left, so the walk goes on once instead of pausing.
    ctx = { ...ctx, scenario: 'long' };
    await open({ range: '90d', q: 'no such text anywhere zq' });
    await until(() => $('[data-testid="list-search-all"]') !== null && $('[data-testid="list-edge-bottom"]')?.dataset.state !== 'counting', 'the end', 15000);
    expect($('[data-testid="list-edge-bottom"]')!.textContent).not.toContain('Continue');
    expect($('[data-testid="list-search-all"]')!.textContent).toBe('The text was searched in the body only.Search all fields');
  }, 20000);

  it('shows a failure with retry', async () => {
    ctx = { ...ctx, scenario: 'failing', fail: 'http500' };
    await open({ range: '1h' });
    await until(() => $('[data-testid="list-edge-bottom"]')?.dataset.state === 'failed', 'the failure');
    expect($('[data-testid="list-edge-bottom"]')!.textContent).toMatch(/Could not load rows: The agent answered with an error.*Retry/);
    expect(loaded()).toEqual([]);
  });
});

describe('the place in the address', () => {
  it('follows the scroll once it rests, and a changed condition keeps the place as its time', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    await act(async () => {
      setOffset!(10 * ROW, true);
      setOffset!(10 * ROW, false);
    });
    const row = loaded()[10]!;
    await until(() => addressStore().get().address.anchor === row.row.id, 'the anchor');
    const length = window.history.length;
    expect(window.location.search).toContain(`anchor=${row.row.id}`);
    await act(async () => addressStore().set('query', { w: [{ key: 'level', op: 'gte', value: 'warn' }] }));
    // The row may not match the new condition: its time is the place.
    expect(addressStore().get().address.anchor).toBe(`t:${row.row.t}`);
    const atTime = (s: { op: string; body: Record<string, unknown> }) =>
      s.op === 'rows' && (s.body.anchor as { time?: string } | undefined)?.time === row.row.t && JSON.stringify(s.body).includes('"gte"');
    await until(() => sent.some(atTime), 'the list at that time');
    await until(() => $('[data-testid="time-marker"]') !== null, 'the marker');
    expect($('[data-testid="time-marker"]')!.textContent).toMatch(/^[0-9:.]+ is here$/);
    // One step for the condition, with the anchor in it.
    expect(window.history.length).toBe(length + 1);
  });

  it('a window moved under the same range returns to the start', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    await act(async () => {
      setOffset!(10 * ROW, true);
      setOffset!(10 * ROW, false);
    });
    await until(() => addressStore().get().address.anchor === loaded()[10]!.row.id, 'the anchor');
    // The page's clock moves on: the same range, a later window (as Refresh and live resolve it again).
    ctx = { ...ctx, nowMs: NOW + 60_000 };
    await act(async () => addressStore().set('lab', { fakenow: String(NOW + 60_000) }));
    await until(() => addressStore().get().address.anchor === null, 'the anchor cleared');
  });

  it('the marker of a time sits above the rows of the instant and is not a row', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    const target = loaded()[120]!;
    await act(async () => openListAt(`t:${target.row.t}`));
    await until(() => $('[data-testid="time-marker"]') !== null && loaded().length > 250, 'the marker');
    const holder = $('[data-testid="time-marker"]')!.closest<HTMLElement>('[data-row-id]')!;
    const at = loaded().findIndex((r) => r.row.id === holder.dataset.rowId);
    expect(BigInt(loaded()[at]!.row.t)).toBeLessThanOrEqual(BigInt(target.row.t));
    if (at > 0) expect(BigInt(loaded()[at - 1]!.row.t)).toBeGreaterThan(BigInt(target.row.t));
    expect($('[data-testid="list-count"]')!.textContent).toBe(`${loaded().length.toLocaleString('en-US')} rows loaded`);
  });

  it('opens at a row of a link', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    const target = loaded()[150]!;
    await act(async () => listHandle.goTo(target.row.id));
    // The row itself comes with the walk below it (an inclusive anchor), with no call of its own.
    await until(() => sent.some((s) => s.op === 'rows' && (s.body.anchor as { inclusive?: boolean } | undefined)?.inclusive === true), 'the walk below');
    await until(() => loaded().length > 300 && loaded().some((r) => r.row.id === target.row.id), 'both sides');
    expect(addressStore().get().address.anchor).toBe(target.row.id);
    const at = loaded().findIndex((r) => r.row.id === target.row.id);
    expect(at).toBeGreaterThan(50);
    expect(sent.some((s) => s.op === 'record')).toBe(false);
    expect(scrolledTo.at(-1)).toBe(at * ROW);
  });

  it('follows openListAt after it has opened, as the chart and "go to time" use it', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    const target = loaded()[180]!;
    await act(async () => openListAt(`t:${target.row.t}`));
    await until(() => loaded().length > 250 && sent.some((s) => (s.body.anchor as { time?: string } | undefined)?.time === target.row.t), 'the list at the instant');
    const at = loaded().findIndex((r) => r.row.t === target.row.t);
    await until(() => scrolledTo.at(-1) === at * ROW, 'the instant at the top');
  });

  it('a zoom keeps the rows in the new range and the row at the top', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    await act(async () => {
      setOffset!(40 * ROW, true);
      setOffset!(40 * ROW, false);
    });
    const top = loaded()[40]!;
    await until(() => addressStore().get().address.anchor === top.row.id, 'the anchor');
    const s = (k: number) => Number(BigInt(loaded()[k]!.row.t) / 1_000_000_000n);
    const after = s(150) + 1;
    const before = s(10);
    const asked = sent.length;
    await act(async () => addressStore().set('time', { range: { kind: 'absolute', after, before } }));
    await until(() => (rowsStore().get().key ?? '').includes(`"before":${before}`), 'the new question');
    const kept = loaded();
    expect(kept.length).toBeGreaterThan(100);
    const lo = BigInt(after) * 1_000_000_000n;
    const hi = BigInt(before) * 1_000_000_000n;
    expect(kept.every((r) => BigInt(r.row.t) >= lo && BigInt(r.row.t) < hi)).toBe(true);
    expect(kept.some((r) => r.row.id === top.row.id)).toBe(true);
    expect(addressStore().get().address.anchor).toBe(top.row.id);
    // Nothing was asked again from an end of the range for the rows kept.
    expect(sent.slice(asked).filter((x) => x.op === 'rows' && !x.body.anchor)).toEqual([]);
    const at = kept.findIndex((r) => r.row.id === top.row.id);
    await until(() => scrolledTo.at(-1) === at * ROW, 'the same row at the top');
  });

  it('publishes the hovered row and what the answers say about the query', async () => {
    await open({ range: '6h', q: 'timeout' });
    await until(() => loaded().length > 0, 'rows');
    const row = $$('[data-row-id]')[2]!;
    await act(async () => void row.querySelector('[data-path="level"]')!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })));
    expect(rowsStore().getHoveredRow()).toEqual({ id: loaded()[2]!.row.id, t: loaded()[2]!.row.t });
    await until(() => outcomeStore.entries().some(([src, o]) => src === 'list' && o.searched.includes('text')), 'the outcome');
  });
});

describe('a place outside the range', () => {
  it('by time: dropped, the list shows the range from its end, names the time and offers to widen', async () => {
    const ns = `${NOW_S - 2 * 3600}000000000`;
    await open({ range: '1h', zone: 'utc' });
    await until(() => loaded().length === 200, 'the newest rows');
    await act(async () => root?.unmount());
    el.remove();
    sent.length = 0;
    // A reload of an address whose relative range slid past the list's place.
    await open({ range: '1h', zone: 'utc', anchor: `t:${ns}` });
    await until(() => loaded().length === 200, 'the newest rows');
    expect(sent.some((r) => (r.body.anchor as { time?: string } | undefined)?.time === ns)).toBe(false);
    expect(addressStore().get().address.anchor).toBeNull();
    const note = $('[data-testid="list-note"]')!;
    expect(note.textContent).toMatch(
      /^The list's place, \d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC, is before the start of the range: the list shows the range from its newest end\.Widen the range to include it$/,
    );
    const widen = [...note.querySelectorAll('button')].find((b) => b.textContent === 'Widen the range to include it')!;
    await act(async () => widen.click());
    const a = addressStore().get().address;
    expect(a.anchor).toBe(`t:${ns}`);
    expect(a.range.kind).toBe('relative');
    expect(a.range.kind === 'relative' && a.range.seconds > 2 * 3600).toBe(true);
    await until(() => $('[data-testid="list-note"]') === null, 'the note gone');
  });

  it('by row: dropped after the plugin refuses it, the list shows the range from its end and says so', async () => {
    await open({ range: '3h', order: 'oldest' });
    await until(() => loaded().length > 0, 'the oldest rows');
    const old = loaded()[0]!.row;
    await act(async () => root?.unmount());
    el.remove();
    await open({ range: '1h', anchor: old.id });
    await until(() => loaded().length === 200, 'the newest rows');
    expect(addressStore().get().address.anchor).toBeNull();
    expect($('[data-testid="list-note"]')!.textContent).toBe("The list's place is outside the range: the list shows the range from its newest end.");
  });
});

describe('reading', () => {
  it('a click opens the record; the keyboard moves a cursor and Enter opens', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length > 0, 'rows');
    const rows = $$('[data-row-id]');
    await act(async () => rows[3]!.querySelector('[data-path="body"], [data-path^="body."], [data-path^="attributes."]')!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(addressStore().get().address.rec).toBe(rows[3]!.dataset.rowId);

    const s = scroller();
    s.focus();
    const key = (k: string) => act(async () => void s.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true })));
    // The click put the cursor on the row it opened.
    await key('ArrowDown');
    await key('ArrowDown');
    expect(s.getAttribute('aria-activedescendant')).toBe('list-row-5');
    await key('ArrowUp');
    expect(s.getAttribute('aria-activedescendant')).toBe('list-row-4');
    await key('Enter');
    expect(addressStore().get().address.rec).toBe(loaded()[4]!.row.id);
  });

  it('copying a selection across rows copies the rows whole', async () => {
    await open({ range: '1h', zone: 'utc' });
    await until(() => loaded().length > 0, 'rows');
    const rows = $$('[data-row-id]');
    const range = document.createRange();
    range.setStart(rows[1]!.querySelector('[data-path="level"]')!, 0);
    range.setEnd(rows[3]!.querySelector('[data-path="level"]')!, 0);
    const sel = document.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    const data: Record<string, string> = {};
    const ev = new Event('copy', { bubbles: true, cancelable: true });
    Object.defineProperty(ev, 'clipboardData', { value: { setData: (t: string, v: string) => (data[t] = v) } });
    await act(async () => void rows[2]!.dispatchEvent(ev));
    expect(ev.defaultPrevented).toBe(true);
    const lines = data['text/plain']!.split('\n');
    expect(lines).toHaveLength(3);
    const lr = loaded()[1]!;
    expect(lines[0]).toMatch(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{9} UTC /);
    expect(lines[0]!.endsWith(messageText(lr.row))).toBe(true);
    sel.removeAllRanges();
  });

  it('a value offers the shared value menu, which writes the condition', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length > 0, 'rows');
    const service = $$('[data-row-id]')[0]!.querySelector<HTMLElement>(`[data-path="resource.attributes.service.name"]`)!;
    await act(async () => void service.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })));
    await until(() => document.querySelector('[role="menu"]') !== null, 'the menu');
    const include = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Include')!;
    await act(async () => include.click());
    const name = loaded()[0]!.resource.find(([k]) => k === 'service.name')?.[1] ?? null;
    expect(addressStore().get().address.w).toEqual([{ key: 'resource.attributes.service.name', op: 'in', values: [name] }]);
  });
});

describe('the second visit', () => {
  it('live rows go to their place by time; the view does not move; marked new', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    await act(async () => {
      setOffset!(40 * ROW, true);
      setOffset!(40 * ROW, false);
    });
    const before = scrolledTo.length;
    const rows = loaded();
    const shifted = (k: number, id: string) => ({ ...rows[k]!, row: { ...rows[k]!.row, id, t: (BigInt(rows[k]!.row.t) + 1n).toString() } });
    // One late row below the view, one above it: the view moves down by the height of the one above.
    let added = 0;
    await act(async () => void (added = listHandle.add([shifted(100, 'late'), shifted(10, 'above')])));
    expect(added).toBe(2);
    const ids = loaded().map((r) => r.row.id);
    expect(ids.indexOf('late')).toBe(ids.indexOf(rows[100]!.row.id) - 1);
    expect(ids.indexOf('above')).toBe(10);
    expect(scrolledTo.slice(before).at(-1)).toBe(41 * ROW);
    expect(listHandle.current()).toMatchObject({ topLetGo: false, atHead: false });
  });

  it('the line at the top shows what live mode says, with its action', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    const run = { n: 0 };
    await act(async () => listHandle.setTopLine({ text: '3 new lines', action: { label: 'Show', run: () => run.n++ } }));
    const top = $('[data-testid="list-edge-top"]')!;
    expect(top.textContent).toBe('3 new linesShow');
    await act(async () => top.querySelector('button')!.click());
    expect(run.n).toBe(1);
    await act(async () => listHandle.setTopLine(null));
    expect($('[data-testid="list-edge-top"]')!.textContent).toMatch(/^Newest end of the range/);
  });

  it('a refresh that moved only the window and failed keeps the rows, marked, with Retry', async () => {
    await open({ range: `${NOW_S - 3600}-${NOW_S + 1}` });
    await until(() => loaded().length === 200, 'rows');
    const held = loaded().map((r) => r.row.id);
    ctx = { ...ctx, scenario: 'failing', fail: 'http500' };
    await act(async () => addressStore().set('time', { range: { kind: 'absolute', after: NOW_S - 3500, before: NOW_S + 101 } }));
    await until(() => $('[data-testid="list-edge-top"]')?.dataset.state === 'stale', 'the stale line');
    expect($('[data-testid="list-edge-top"]')!.textContent).toMatch(/^As of .+: could not refresh\. The agent answered with an error.*Retry$/);
    expect(loaded().map((r) => r.row.id)).toEqual(held);
    // A changed question never shows the old rows.
    await act(async () => addressStore().set('query', { q: 'cart' }));
    await until(() => $('[data-testid="list-edge-bottom"]')?.dataset.state === 'failed', 'the failure');
    expect(loaded()).toEqual([]);
  });

  it('compact density, dimmer nanoseconds, the open record followed, plural and scoped issues', async () => {
    densityStore().set('compact');
    await open({ range: `${NOW_S - 72 * 3600}-${NOW_S + 1}` });
    await until(() => loaded().length === 200, 'rows');
    expect($('[data-testid="list"]')!.dataset.density).toBe('compact');
    expect($('[data-row-id] > div')!.className).toMatch(/py-0 leading-4/);
    await act(async () => densityStore().set('comfortable'));
    // Nine digits only where a neighbour shares the millisecond, the last six dimmer.
    for (const t of $$('[data-time]')) expect(!!t.querySelector('[data-ns]')).toBe(/\.\d{9}$/.test(t.textContent!));
    // The open record set from elsewhere moves the cursor; one not held clears it.
    const id = loaded()[2]!.row.id;
    await act(async () => addressStore().set('record', { rec: id }));
    expect($('[data-cursor]')!.closest<HTMLElement>('[data-row-id]')!.dataset.rowId).toBe(id);
    await act(async () => addressStore().set('record', { rec: 'not-held' }));
    expect($('[data-cursor]')).toBeNull();
    expect($('[data-testid="list-count"]')!.textContent).toBe('200 rows loaded');
  });
});

/** Where a drawn row sits in the view: its place in the list less the scroll position. */
function placeInView(id: string): number {
  const row = $(`[data-row-id="${id}"]`)!;
  return Number(/translateY\((-?[\d.]+)px\)/.exec(row.style.transform)![1]) - scroller().scrollTop;
}

describe('the third visit', () => {
  it('the row under the reader stays on its pixel while rows are inserted above it many times', async () => {
    const dpr = 2.03125;
    snap = { dpr, st: 0 };
    Object.defineProperty(window, 'devicePixelRatio', { configurable: true, value: dpr });
    try {
      await open({ range: '1h' });
      await until(() => loaded().length === 200, 'rows');
      const settle = () => act(async () => new Promise((r) => setTimeout(r, 15)));
      await act(async () => void (scroller().scrollTop = 40 * ROW + 7));
      await settle();
      const reader = loaded()[40]!;
      const first = placeInView(reader.row.id);
      const head = loaded()[0]!;
      const places: number[] = [];
      for (let k = 1; k <= 40; k++) {
        const row = { ...head, row: { ...head.row, id: `live-${k}`, t: (BigInt(head.row.t) + BigInt(k)).toString() } };
        await act(async () => void listHandle.add([row]));
        await settle();
        places.push(placeInView(reader.row.id));
      }
      // Each write lands on a device pixel, so the place may differ by less than half a device pixel; it
      // never adds up (relative moves drift by 0.12 px a row here, 5 px over these 40 rows).
      for (const p of places) expect(Math.abs(p - first)).toBeLessThanOrEqual(0.5 / dpr + 1e-9);
      expect(loaded()[0]!.row.id).toBe('live-40');
    } finally {
      Object.defineProperty(window, 'devicePixelRatio', { configurable: true, value: 1 });
    }
  });

  it('replaceHead: the page becomes the newest end, the view and the place go to the head, the cursor and the mark follow the rows', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    await act(async () => {
      setOffset!(40 * ROW, true);
      setOffset!(40 * ROW, false);
    });
    await until(() => addressStore().get().address.anchor === loaded()[40]!.row.id, 'the anchor');
    const held = loaded();
    // A click puts the cursor on a row and opens its record.
    await act(async () => $(`[data-row-id="${held[45]!.row.id}"] [data-path="level"]`)!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    const like = (id: string, dt: bigint) => ({ ...held[0]!, row: { ...held[0]!.row, id, t: (BigInt(held[0]!.row.t) + dt).toString() } });
    const page = [like('new-2', 2n), like('new-1', 1n), ...held.slice(0, 60)];
    const asked = sent.length;
    let ok = false;
    await act(async () => void (ok = listHandle.replaceHead(page)));
    expect(ok).toBe(true);
    expect(loaded().slice(0, page.length).map((r) => r.row.id)).toEqual(page.map((r) => r.row.id));
    expect(scrolledTo.at(-1)).toBe(0);
    expect(addressStore().get().address.anchor).toBeNull();
    expect(listHandle.current()).toMatchObject({ atHead: true, topLetGo: false, head: page[0] });
    // The page holds that row: the cursor and the open record's mark stay on it.
    expect($('[data-cursor]')!.closest<HTMLElement>('[data-row-id]')!.dataset.rowId).toBe(held[45]!.row.id);
    expect($('[data-open]')!.closest<HTMLElement>('[data-row-id]')!.dataset.rowId).toBe(held[45]!.row.id);
    // Marked new: the two rows the list did not hold.
    expect($$('[data-row-id]').filter((r) => r.querySelector('[title="Added by live mode"]')).map((r) => r.dataset.rowId)).toEqual(['new-2', 'new-1']);
    // The view is near the bottom of 62 rows: the bottom is asked from the page's last row, by id, and the
    // rows below follow the page with no gap.
    await until(() => sent.slice(asked).some((x) => x.op === 'rows'), 'the walk below');
    expect(sent.slice(asked).find((x) => x.op === 'rows')!.body).toMatchObject({ direction: 'backward', anchor: { id: held[59]!.row.id } });
    await until(() => loaded().length > 62, 'the rows below');
    expect(loaded().slice(2, 2 + held.length).map((r) => r.row.id)).toEqual(held.map((r) => r.row.id));
    // A page without that row: the cursor is cleared, the mark goes, the record stays open.
    await act(async () => void listHandle.replaceHead([like('new-3', 3n), ...page.slice(0, 10)]));
    expect($('[data-cursor]')).toBeNull();
    expect($('[data-open]')).toBeNull();
    expect(addressStore().get().address.rec).toBe(held[45]!.row.id);
    expect(listHandle.replaceHead([])).toBe(false);
  });

  it('replaceHead refuses a list oldest first', async () => {
    await open({ range: '1h', order: 'oldest' });
    await until(() => loaded().length === 200, 'rows');
    const before = loaded();
    let ok = true;
    await act(async () => void (ok = listHandle.replaceHead(before.slice(0, 5))));
    expect(ok).toBe(false);
    expect(loaded()).toBe(before);
  });

  it('the top line is not a live region, and says when rows newer than the end of the range are held', async () => {
    await open({ range: '1h', zone: 'utc' });
    await until(() => loaded().length === 200, 'rows');
    const top = $('[data-testid="list-edge-top"]')!;
    expect(top.getAttribute('role')).toBeNull();
    expect(top.closest('[aria-live]')).toBeNull();
    expect(top.textContent).toMatch(/^Newest end of the range/);
    const head = loaded()[0]!;
    const later = { ...head, row: { ...head.row, id: 'later', t: ((BigInt(NOW_S) + 75n) * 1_000_000_000n).toString() } };
    await act(async () => void listHandle.add([later]));
    const when = new Date((NOW_S + 75) * 1000).toISOString().slice(11, 19);
    expect($('[data-testid="list-edge-top"]')!.textContent).toBe(`Newest lines loaded: up to ${when} UTC`);
  });

  it('a refresh that moved only the window keeps the rows until its first answer; a changed text never shows them', async () => {
    await open({ range: `${NOW_S - 3600}-${NOW_S + 1}` });
    await until(() => loaded().length === 200, 'rows');
    const held = loaded().map((r) => r.row.id);
    delayMs = 60;
    await act(async () => addressStore().set('time', { range: { kind: 'absolute', after: NOW_S - 3500, before: NOW_S + 101 } }));
    // While the new question waits for its first answer, the rows held before stay.
    expect($('[data-testid="list-edge-bottom"]')!.dataset.state).toBe('loading');
    expect(loaded().map((r) => r.row.id)).toEqual(held);
    let blank = false;
    await until(() => {
      if (loaded().length === 0) blank = true;
      return $('[data-testid="list-edge-bottom"]')!.dataset.state === 'complete';
    }, 'the first answer');
    expect(blank).toBe(false);
    expect(rowsStore().get().key).toContain(`"before":${NOW_S + 101}`);
    expect(loaded().length).toBe(200);
    await act(async () => addressStore().set('query', { q: 'cart' }));
    expect(loaded()).toEqual([]);
    await until(() => loaded().length > 0, 'the rows of the changed text');
  });

  it('Escape in the value menu gives the keyboard back to the list at once, so Enter opens the record', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length > 0, 'rows');
    const row = $$('[data-row-id]')[2]!;
    await act(async () => row.querySelector('[data-path="level"]')!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    const service = row.querySelector<HTMLElement>('[data-path="resource.attributes.service.name"]')!;
    await act(async () => void service.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })));
    await until(() => document.querySelector('[role="menu"]') !== null, 'the menu');
    const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
    // Escape gives the scroller the focus in the same task, so the very next key reaches the list; no
    // timer is involved, which keeps this deterministic under load.
    act(() => void menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })));
    expect(document.activeElement).toBe(scroller());
    await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })));
    await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(addressStore().get().address.rec).toBe(loaded()[3]!.row.id);
    expect(document.activeElement).toBe(scroller());
  });

  it('a link to a row that no longer exists says so in plain words and opens at its place in time', async () => {
    await open({ range: '1h' });
    await until(() => loaded().length === 200, 'rows');
    const target = loaded()[120]!;
    // The fake has no service 999: that record's file is gone, and the plugin says `anchor_gone`.
    const gone = target.row.id.replace(/\.\d+\.(\d+)$/, '.999.$1');
    await act(async () => listHandle.goTo(gone));
    await until(() => $('[data-testid="list-note"]') !== null, 'the note');
    expect($('[data-testid="list-note"]')!.textContent).toBe('The record of this link no longer exists; the list opens where it was.');
    await until(() => loaded().length > 250, 'both sides');
    expect(($('[data-testid="list-issues"]')?.textContent ?? '').includes('no longer exists')).toBe(false);
    // The rows of the view's top are those at the gone record's time.
    const at = loaded().findIndex((r) => BigInt(r.row.t) <= BigInt(target.row.t));
    await until(() => scrolledTo.at(-1) === at * ROW, 'the place in time at the top');
  });
});
