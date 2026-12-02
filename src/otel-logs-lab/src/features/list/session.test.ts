// The list's loading against the fake plugin through the real runner, without React: scrolling far in
// both directions by identity, the bound on rows held, anchors in the middle, and the 20-second rule.

import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from '../../api/client';
import { PartsRunner, forgetRows, rowsSpec, type RowsAcc } from '../../api/parts';
import { dataset } from '../../fake/data';
import { validateAnswer } from '../../api/validate';
import type { Query, RowsRequest } from '../../api/wire';
import { handle, type FakeContext } from '../../fake/plugin';
import type { LoadedRow } from '../../state/rows';
import { END, type Start } from './anchor';
import { ListSession, type Order, type SessionOptions } from './session';
import type { Side } from './window';

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const CTX: FakeContext = { scenario: 'default', seed: 7, nowMs: NOW };

function fakeTransport(c: FakeContext): Transport {
  return async (op, request) => {
    const r = handle(request, c);
    if (r.status === 400) throw new ApiError({ kind: 'rejected', error: JSON.parse(r.body).error });
    if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
    const body = JSON.parse(r.body);
    const problems = validateAnswer(op, body);
    if (problems.length > 0) throw new ApiError({ kind: 'drift', problems });
    return body;
  };
}

const query = (hours: number, extra: Partial<Query> = {}): Query => ({ after: NOW_S - hours * 3600, before: NOW_S + 1, where: [], ...extra });

type Runner = PartsRunner<'rows', RowsAcc>;

/** Waits until the runner is not sending: at rest, waiting for "continue", failed or idle. */
function rest(r: Runner): Promise<void> {
  const settled = () => {
    const s = r.getSnapshot().state;
    return !(s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null));
  };
  if (settled()) return Promise.resolve();
  return new Promise((resolve) => {
    const off = r.subscribe(() => {
      if (!settled()) return;
      off();
      resolve();
    });
  });
}

/** Plays the part of `useListSession`: one runner per side, asked whatever the session asks. */
class Driver {
  readonly runners: Record<Side, Runner>;
  constructor(
    readonly session: ListSession,
    budgetMs = Number.POSITIVE_INFINITY,
    ctx: FakeContext = CTX,
  ) {
    const opts = { transport: fakeTransport(ctx), budgetMs };
    this.runners = { top: new PartsRunner(rowsSpec, opts), bottom: new PartsRunner(rowsSpec, opts) };
  }

  private sync(): void {
    for (const side of ['top', 'bottom'] as const) {
      const req = this.session.request(side);
      if (req) this.runners[side].ask(req);
      else if (this.runners[side].getSnapshot().key !== null) this.runners[side].clear();
    }
  }

  async settle(): Promise<void> {
    this.sync();
    await Promise.all([rest(this.runners.top), rest(this.runners.bottom)]);
    this.consume();
  }

  consume(): void {
    // Twice: the top waits for the bottom to place the middle.
    for (let i = 0; i < 2; i++)
      for (const side of ['bottom', 'top'] as const) {
        const r = this.runners[side];
        this.session.consume(side, r.getSnapshot(), () => r.take(forgetRows));
      }
  }

  /** The view reaches one end: loads there once. */
  async scroll(side: Side): Promise<void> {
    const d = this.session.demand(side, this.runners[side].getSnapshot());
    if (d === 'more') this.runners[side].more();
    await this.settle();
  }

  ids(): string[] {
    return this.session.window.rows.map((r) => r.row.id);
  }
}

/** Every matching row of the window, in the order given, by a plain walk to the end. */
async function scan(q: Query, order: Order): Promise<LoadedRow[]> {
  const runner = new PartsRunner(rowsSpec, { transport: fakeTransport(CTX), budgetMs: Number.POSITIVE_INFINITY });
  runner.ask({ op: 'rows', query: q, limit: 500, direction: order === 'newest' ? 'backward' : 'forward' } satisfies RowsRequest, {
    target: Number.POSITIVE_INFINITY,
  });
  await rest(runner);
  const acc = runner.getSnapshot().data!;
  return acc.rows.map((row) => ({ row, resource: acc.resources[row.resource]!, scope: acc.scopes[row.scope]! }));
}

/** The window is a run of the scan without gaps or repeats. */
function expectContiguous(d: Driver, truth: string[]) {
  const ids = d.ids();
  if (ids.length === 0) return;
  const at = truth.indexOf(ids[0]!);
  expect(at).toBeGreaterThanOrEqual(0);
  expect(ids).toEqual(truth.slice(at, at + ids.length));
}

const SMALL: SessionOptions = { max: 300, limit: 50 };

function session(q: Query, order: Order, start: Start = END, opts: SessionOptions = SMALL) {
  return new ListSession('k', q, order, start, opts);
}

describe('the list loads by identity in both directions', () => {
  for (const order of ['newest', 'oldest'] as const) {
    it(`walks to the far end and back, holding at most the bound (${order} first)`, async () => {
      const q = query(1);
      const truth = (await scan(q, order)).map((r) => r.row.id);
      expect(truth.length).toBeGreaterThan(1000);
      const d = new Driver(session(q, order));
      await d.settle();
      expect(d.ids()).toEqual(truth.slice(0, 50));
      expect(d.session.window.ends.top).toBe(true);

      let sawTrim = false;
      for (let i = 0; i < 200 && !d.session.window.ends.bottom; i++) {
        await d.scroll('bottom');
        expect(d.session.window.size).toBeLessThanOrEqual(300);
        expectContiguous(d, truth);
        sawTrim ||= d.session.window.trimmed.top;
      }
      expect(sawTrim).toBe(true);
      expect(d.session.window.ends.bottom).toBe(true);
      expect(d.ids().at(-1)).toBe(truth.at(-1));
      expect(d.session.window.ends.top).toBe(false);
      // Every part was handed over: the runner keeps none of the rows the window holds.
      expect(d.runners.bottom.getSnapshot().data!.rows).toEqual([]);

      for (let i = 0; i < 200 && !d.session.window.ends.top; i++) {
        await d.scroll('top');
        expect(d.session.window.size).toBeLessThanOrEqual(300);
        expectContiguous(d, truth);
      }
      expect(d.session.window.ends.top).toBe(true);
      expect(d.ids()).toEqual(truth.slice(0, 300));
      expect(d.session.window.trimmed.bottom).toBe(true);
    });
  }

  it('holds at most 5,000 rows at the real page size', async () => {
    const q = query(6);
    const truth = (await scan(q, 'newest')).map((r) => r.row.id);
    expect(truth.length).toBeGreaterThan(7000);
    const d = new Driver(session(q, 'newest', END, {}));
    await d.settle();
    while (d.session.window.size < 5000 || !d.session.window.trimmed.top) await d.scroll('bottom');
    expect(d.session.window.size).toBe(5000);
    expectContiguous(d, truth);
    await d.scroll('bottom');
    expect(d.session.window.size).toBe(5000);
    expectContiguous(d, truth);
  });
});

describe('the list opens at an anchor in the middle', () => {
  for (const order of ['newest', 'oldest'] as const) {
    it(`at an instant, with the rows of that instant once (${order} first)`, async () => {
      const q = query(1);
      const scanned = await scan(q, order);
      const truth = scanned.map((r) => r.row.id);
      // An instant that several rows share, so that both inclusive walks return them.
      const i = scanned.findIndex((r, k) => k > 400 && scanned[k + 1]?.row.t === r.row.t);
      expect(i).toBeGreaterThan(0);
      const t = scanned[i]!.row.t;
      const firstAtT = scanned.findIndex((r) => r.row.t === t);
      const d = new Driver(session(q, order, { kind: 'time', ns: t }));
      await d.settle();
      expectContiguous(d, truth);
      // The rows of the bottom start with the first row of that instant in the list's order.
      const ids = d.ids();
      expect(ids).toContain(truth[firstAtT]);
      // Above it only rows past that instant in the list's order; the rows at it once, below.
      const above = ids.slice(0, ids.indexOf(truth[firstAtT]!)).map((id) => scanned.find((r) => r.row.id === id)!.row.t);
      expect(above.length).toBeGreaterThan(40);
      for (const at of above) expect(order === 'newest' ? BigInt(at) > BigInt(t) : BigInt(at) < BigInt(t)).toBe(true);
      expect(new Set(ids).size).toBe(ids.length);
      await d.scroll('top');
      await d.scroll('bottom');
      expectContiguous(d, truth);
    });
  }

  it('the top has started only once its first answer is placed, whichever side answers first', async () => {
    const q = query(1);
    const scanned = await scan(q, 'oldest');
    const t = scanned[300]!.row.t;
    const s = session(q, 'oldest', { kind: 'time', ns: t });
    expect(s.topStarted).toBe(false);
    const d = new Driver(s);
    // Only the bottom answered and was placed: its first row is the pivot, at the top of the list for now.
    d.runners.bottom.ask(s.request('bottom')!);
    await rest(d.runners.bottom);
    s.consume('bottom', d.runners.bottom.getSnapshot(), () => d.runners.bottom.take(forgetRows));
    expect([s.pivot !== null, s.window.indexOf(s.pivot!), s.topStarted]).toEqual([true, 0, false]);
    await d.settle();
    expect(s.topStarted).toBe(true);
    expect(s.window.indexOf(s.pivot!)).toBeGreaterThan(0);
    // A list opened at its end has nothing to wait for above.
    expect(session(q, 'oldest').topStarted).toBe(true);
  });

  it('at a row: the bottom takes it (inclusive), the top does not', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const truth = scanned.map((r) => r.row.id);
    const anchor = scanned[500]!;
    const s = session(q, 'newest', { kind: 'id', id: anchor.row.id });
    expect(s.request('bottom')!.anchor).toEqual({ id: anchor.row.id, inclusive: true });
    expect(s.request('top')!.anchor).toEqual({ id: anchor.row.id, inclusive: false });
    const d = new Driver(s);
    await d.settle();
    expect(d.ids()).toEqual(truth.slice(450, 550));
    expect(s.pivot).toBe(anchor.row.id);
    expect(s.anchorGone).toBe(false);
  });

  it('at a row that no longer exists, from where it was', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const truth = scanned.map((r) => r.row.id);
    // The fake's files of a service it does not have are gone: the plugin answers `anchor_gone`.
    const gone = scanned[500]!.row.id.replace(/\.\d+\.(\d+)$/, '.999.$1');
    const s = session(q, 'newest', { kind: 'id', id: gone });
    const d = new Driver(s);
    await d.settle();
    expectContiguous(d, truth);
    expect(d.ids()).not.toContain(gone);
    expect(s.anchorGone).toBe(true);
    // Rows at the place in time of the gone row: the newest held below it are older, the oldest above newer.
    const t = BigInt(gone.split('.')[0]!);
    const pivot = d.ids().indexOf(s.pivot!);
    expect(BigInt(scanned.find((r) => r.row.id === s.pivot)!.row.t) <= t).toBe(true);
    if (pivot > 0) expect(BigInt(scanned.find((r) => r.row.id === d.ids()[pivot - 1])!.row.t) >= t).toBe(true);
  });

  it('at a row that does not match the conditions: not said to be gone', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const other = scanned.find((r) => r.row.level !== 'error')!;
    const s = session({ ...q, where: [{ key: 'level', op: 'in', values: ['error'] }] }, 'newest', { kind: 'id', id: other.row.id });
    const d = new Driver(s);
    await d.settle();
    expect(d.ids().length).toBeGreaterThan(0);
    expect(d.ids()).not.toContain(other.row.id);
    expect(s.anchorGone).toBe(false);
  });

  it('kept rows of a zoom: nothing asked until the view nears an end, then from those rows', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const truth = scanned.map((r) => r.row.id);
    const s = session(q, 'newest', END, { ...SMALL, keep: { rows: scanned.slice(100, 200), pivot: truth[150]! } });
    expect([s.request('top'), s.request('bottom')]).toEqual([null, null]);
    expect(s.pivot).toBe(truth[150]);
    const d = new Driver(s);
    await d.scroll('top');
    await d.scroll('bottom');
    expect(d.ids()).toEqual(truth.slice(50, 250));
  });
});

describe('a rare search', () => {
  it('waits for "continue" after its budget, and loading more does not go on by itself', async () => {
    // Text that few records carry, over three days: the walk ends its calls before the page is full.
    const q = query(72, { text: { value: 'deadlock', match: 'contains', scope: 'body' } });
    const d = new Driver(session(q, 'newest'), 1);
    await d.settle();
    const view = d.runners.bottom.getSnapshot();
    expect(view.state).toEqual({ kind: 'counting', waiting: 'budget' });
    expect(d.session.demand('bottom', view)).toBe('none');
    expect(d.session.found('bottom', view)).toBe(d.session.window.size);
    d.runners.bottom.continue();
    await d.settle();
    expect(d.runners.bottom.getSnapshot().parts).toBeGreaterThan(view.parts);
  });
});

describe('live mode adds rows at their place by time', () => {
  it('by identity, marked new, a late row among older ones, and past the bound the bottom goes', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const s = session(q, 'newest', END, { max: 100, limit: 50 });
    const d = new Driver(s);
    await d.settle();
    await d.scroll('bottom');
    expect(s.window.size).toBe(100);
    // Rows the list already holds are not added again.
    expect(s.add(scanned.slice(0, 3).reverse())).toBe(0);
    const like = (k: number, id: string, t: bigint): LoadedRow => ({ ...scanned[k]!, row: { ...scanned[k]!.row, id, t: t.toString() } });
    const head = BigInt(scanned[0]!.row.t);
    // A late row, between the 10th and 11th held rows; two new rows at the head; one older than all.
    const late = like(10, 'late', BigInt(scanned[10]!.row.t) + 1n);
    expect(s.add([late, like(0, 'new-0', head + 1n), like(0, 'new-1', head + 2n), like(0, 'old', 1n)])).toBe(3);
    const ids = s.window.rows.map((r) => r.row.id);
    expect(ids.slice(0, 3)).toEqual(['new-1', 'new-0', scanned[0]!.row.id]);
    expect(ids.indexOf('late')).toBe(ids.indexOf(scanned[10]!.row.id) - 1);
    expect(ids).not.toContain('old');
    expect(new Set(s.fresh)).toEqual(new Set(['late', 'new-0', 'new-1']));
    expect(s.window.size).toBe(100);
    expect(s.window.trimmed.bottom).toBe(true);
    expect(s.request('bottom')).toBeNull();
  });
});

describe('live mode replaces the head at a high rate', () => {
  it('lets go of the rows held, shows the page as the newest end, and continues below it without a gap', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const truth = scanned.map((r) => r.row.id);
    const s = session(q, 'newest', END, { max: 300, limit: 50 });
    const d = new Driver(s);
    await d.settle();
    await d.scroll('bottom');
    expect(s.window.size).toBe(100);
    const like = (k: number, id: string, t: bigint): LoadedRow => ({ ...scanned[k]!, row: { ...scanned[k]!.row, id, t: t.toString() } });
    const head = BigInt(scanned[0]!.row.t);
    // A row live added earlier keeps its mark; rows held before are not new; rows not held before are.
    expect(s.add([like(0, 'new-a', head + 1n)])).toBe(1);
    const page = [like(0, 'new-c', head + 3n), like(0, 'new-b', head + 2n), like(0, 'new-a', head + 1n), ...scanned.slice(0, 30)];
    const version = s.version;
    expect(s.replaceHead(page)).toBe(true);
    expect(s.version).toBeGreaterThan(version);
    expect(d.ids()).toEqual(page.map((r) => r.row.id));
    expect(new Set(s.fresh)).toEqual(new Set(['new-a', 'new-b', 'new-c']));
    expect(s.window.ends).toEqual({ top: true, bottom: false });
    expect(s.window.trimmed).toEqual({ top: false, bottom: false });
    expect([s.request('top'), s.request('bottom')]).toEqual([null, null]);
    // Scrolling down asks from the oldest row of the page, by id, and the rows below follow it with no gap.
    await d.scroll('bottom');
    expect(s.request('bottom')!.anchor).toEqual({ id: truth[29] });
    expect(d.ids().slice(3)).toEqual(truth.slice(0, d.ids().length - 3));
    expect(d.ids().length).toBe(33 + 50);
    await d.scroll('bottom');
    expect(d.ids().slice(3)).toEqual(truth.slice(0, d.ids().length - 3));
    // Nothing is asked at the top: the page is the end of the range.
    expect(s.demand('top', d.runners.top.getSnapshot())).toBe('none');
  });

  it('holds at most the bound, and refuses oldest first or no rows', async () => {
    const q = query(1);
    const scanned = await scan(q, 'newest');
    const s = session(q, 'newest', END, { max: 20, limit: 10 });
    expect(s.replaceHead([])).toBe(false);
    expect(s.replaceHead(scanned.slice(0, 50))).toBe(true);
    expect(s.window.rows.map((r) => r.row.id)).toEqual(scanned.slice(0, 20).map((r) => r.row.id));
    const old = session(q, 'oldest', END, { max: 20, limit: 10 });
    const d = new Driver(old);
    await d.settle();
    const before = d.ids();
    expect(old.replaceHead(scanned.slice(0, 5))).toBe(false);
    expect(d.ids()).toEqual(before);
  });
});

describe('a file whose rows cannot be read (R10, the fake\'s unreadable-rows)', () => {
  it('a short or empty page does not end the list: it walks to the end, every other row once, and names the file once', async () => {
    const ctx: FakeContext = { ...CTX, scenario: 'unreadable-rows' };
    const q = query(6);
    const d = new Driver(new ListSession('k', q, 'newest', END, { limit: 40 }), Number.POSITIVE_INFINITY, ctx);
    await d.settle();
    for (let i = 0; i < 400 && !d.session.window.ends.bottom; i++) await d.scroll('bottom');
    expect(d.session.window.ends.bottom).toBe(true);
    const ids = d.ids();
    expect(new Set(ids).size).toBe(ids.length);
    const ds = dataset('small', 7);
    const bad = ds.hours(NOW).last - 1;
    let want = 0;
    for (let h = ds.hours(NOW).first; h <= ds.hours(NOW).last; h++)
      for (let svc = 0; svc < ds.services.length; svc++)
        for (const r of ds.block(svc, h).records) if (r.arrivalMs <= NOW && r.tSec >= q.after && r.tSec < q.before && !(svc === 1 && h === bad)) want++;
    expect(ids.length).toBe(want);
    // The runner's issues of the walk, as the list's line counts them: one file, though many pages named it.
    const failed = d.runners.bottom.getSnapshot().issues.filter((x) => x.kind === 'source_failed');
    expect(failed.map((x) => ('files' in x ? x.files : 0))).toEqual([1]);
  });
});

describe('a high-rate head of live mode newer than the window (L3d-c)', () => {
  it('the bottom continues from the window\'s end, not from a row the plugin would refuse as an anchor, and marks the skipped lines', async () => {
    const q = query(6);
    const d = new Driver(new ListSession('k', q, 'newest', END, { limit: 40 }));
    await d.settle();
    const sample = d.session.window.rows[0]!;
    const later = BigInt(q.before + 30) * 1_000_000_000n;
    const head: LoadedRow[] = [0, 1, 2].map((i) => ({ ...sample, row: { ...sample.row, id: `live-${i}`, t: String(later - BigInt(i)) } }));
    expect(d.session.replaceHead(head)).toBe(true);
    await d.scroll('bottom');
    expect(d.runners.bottom.getSnapshot().state.kind).not.toBe('failed');
    const ids = d.ids();
    expect(ids.slice(0, 3)).toEqual(['live-0', 'live-1', 'live-2']);
    expect(ids.length).toBeGreaterThan(3);
    // The first row of the window follows the skipped lines; it is the window's newest row.
    expect([...d.session.gaps]).toEqual([ids[3]]);
    expect(ids[3]).toBe(sample.row.id);
  });
});
