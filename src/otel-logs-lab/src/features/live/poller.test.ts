// The live loop with a manual clock: late records against the fake plugin's moving clock (at their place in
// the list), no duplicates, the chart's head counted on each poll, no restart of the list, the heartbeat,
// the high-rate rule both ways, the hidden tab, the adaptive interval, pause and resume, a question changed
// mid-poll, busy and failures, and nothing left running after it stops.

import { describe, expect, it } from 'vitest';
import { ApiError, pageShape, type Transport } from '../../api/client';
import { rowsSpec, type Clock } from '../../api/parts';
import { validateAnswer } from '../../api/validate';
import type { Query, RowsAnswer, RowsRequest, StatsAnswer, StatsRequest, TimelineAnswer } from '../../api/wire';
import { dataset } from '../../fake/data';
import { handle, type FakeContext } from '../../fake/plugin';
import { resolveRows, type LoadedRow } from '../../state/rows';
import { sectionKey, StatsCoordinator } from '../../state/stats';
import { RowWindow } from '../list/window';
import {
  HIDDEN_JUMP_MS,
  LivePoller,
  MARGIN_S,
  MAX_FAIL_INTERVAL_MS,
  MIN_INTERVAL_MS,
  NOTICE_MS,
  PAGE_ROWS,
  type LiveList,
  type LiveQuestion,
  type PollerEnv,
  headRate,
} from './poller';
import { topLineWords } from './words';

const T0 = Date.UTC(2026, 10, 30, 12, 0, 0, 0);
const T0S = Math.floor(T0 / 1000);
const DAY = 86_400;

class ManualClock implements Clock {
  t = 0;
  private seq = 0;
  private timers: { at: number; fn: () => void; id: number }[] = [];
  now = () => this.t;
  setTimeout = (fn: () => void, ms: number) => {
    const id = ++this.seq;
    this.timers.push({ at: this.t + Math.max(0, ms), fn, id });
    return id;
  };
  clearTimeout = (h: unknown) => {
    this.timers = this.timers.filter((x) => x.id !== h);
  };
  pending(): number {
    return this.timers.length;
  }
  /** Moves the clock, firing due timers in order and letting answers in between. */
  async advance(ms: number): Promise<void> {
    const end = this.t + ms;
    for (;;) {
      await flush();
      this.timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const next = this.timers[0];
      if (!next || next.at > end) break;
      this.timers.shift();
      this.t = next.at;
      next.fn();
    }
    this.t = end;
    await flush();
  }
}

async function flush(): Promise<void> {
  for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0));
}

/** The list's merge (its own `RowWindow`), newest first, with the head state set by the test. */
class FakeList implements LiveList {
  key = 'k1';
  win = new RowWindow();
  atHead = true;
  topLetGo = false;
  /** Every call to `add`, as given. */
  added: LoadedRow[][] = [];
  goToHeadCalls = 0;
  readonly listeners = new Set<() => void>();
  constructor(rows: LoadedRow[] = []) {
    this.set(rows);
  }
  set(rowsNewestFirst: LoadedRow[]): void {
    this.win = new RowWindow();
    this.win.add('bottom', rowsNewestFirst);
    this.win.reachEnd('top');
  }
  get rows(): readonly LoadedRow[] {
    return this.win.rows;
  }
  current = () => ({ key: this.key, head: this.win.edge('top') ?? null, atHead: this.atHead, topLetGo: this.topLetGo });
  loaded = (key: string) => (key === this.key ? this.win.rows : null);
  add = (rows: readonly LoadedRow[]) => {
    this.added.push([...rows]);
    if (this.topLetGo) return 0;
    return this.win.merge(rows, true, 'bottom').added;
  };
  /** Every call to `replaceHead`, as given. */
  replaced: LoadedRow[][] = [];
  /** As the list: the page becomes the newest end and the view goes to it. */
  replaceHead = (rows: readonly LoadedRow[]) => {
    if (rows.length === 0) return false;
    this.replaced.push([...rows]);
    this.win.replace(rows);
    this.topLetGo = false;
    this.atHead = true;
    this.notify();
    return true;
  };
  goToHead = () => {
    this.goToHeadCalls++;
    this.atHead = true;
    this.notify();
  };
  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };
  notify(): void {
    for (const l of [...this.listeners]) l();
  }
  allAdded(): LoadedRow[] {
    return this.added.flat();
  }
}

// ---------------------------------------------------------------------------
// A small scripted plugin: records with times and arrivals, `rows` backward with continuations.

interface Rec {
  id: string;
  tMs: number;
  arrivalMs: number;
}

interface Script {
  records: Rec[];
  tookMs: number;
  /** Answers busy this many more times. */
  busy: number;
  /** Fails with HTTP 500 while true. */
  failing: boolean;
  /** Answers wait for `release()`. */
  hold: boolean;
  calls: { request: RowsRequest; signal: AbortSignal }[];
  held: (() => void)[];
}

function scripted(clock: ManualClock, s: Script): Transport {
  return ((op: string, request: RowsRequest, signal: AbortSignal) => {
    if (op !== 'rows') throw new Error(op);
    s.calls.push({ request, signal });
    const answer = (): unknown => {
      if (s.busy > 0) {
        s.busy--;
        return { status: { busy: true, retry_after_ms: 300 } };
      }
      if (s.failing) throw new ApiError({ kind: 'http', status: 500, message: 'simulated' });
      const wall = T0 + clock.now();
      const { after, before } = request.query;
      const match = s.records
        .filter((r) => r.arrivalMs <= wall && r.tMs >= after * 1000 && r.tMs < before * 1000)
        .sort((a, b) => b.tMs - a.tMs || (a.id < b.id ? 1 : -1));
      const offset = (request.next as { offset?: number } | undefined)?.offset ?? 0;
      const page = match.slice(offset, offset + request.limit);
      const complete = offset + page.length >= match.length;
      const a: RowsAnswer = {
        rows: page.map((r) => ({ id: r.id, t: String(BigInt(r.tMs) * 1_000_000n), t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [] })),
        resources: [[['service.name', 'svc']]],
        scopes: [{ name: 'x', version: '', attributes: [] }],
        status: {
          complete,
          covered: { after: complete ? after : Math.floor(page[page.length - 1]!.tMs / 1000), before },
          ...(complete ? {} : { next: { v: 1, offset: offset + page.length } }),
          settled_before: before - DAY,
          took_ms: s.tookMs,
        },
      };
      return a;
    };
    return new Promise((resolve, reject) => {
      const go = () => {
        if (signal.aborted) return reject(new ApiError({ kind: 'aborted' }));
        try {
          resolve(answer() as never);
        } catch (e) {
          reject(e);
        }
      };
      signal.addEventListener('abort', () => reject(new ApiError({ kind: 'aborted' })), { once: true });
      if (s.hold) s.held.push(go);
      else go();
    });
  }) as Transport;
}

function script(patch: Partial<Script> = {}): Script {
  return { records: [], tookMs: 50, busy: 0, failing: false, hold: false, calls: [], held: [], ...patch };
}

const query = (before: number, rangeSeconds: number, extra: Partial<Query> = {}): Query => ({ after: before - rangeSeconds, before, where: [], ...extra });

function setup(
  opts: { transport?: (c: ManualClock) => Transport; s?: Script; list?: FakeList; rangeSeconds?: number; refreshHead?: (c: ManualClock) => PollerEnv['refreshHead'] } = {},
) {
  const clock = new ManualClock();
  const s = opts.s ?? script();
  const list = opts.list ?? new FakeList();
  const jumps: number[] = [];
  const heads: [number, number, number][] = [];
  const rangeSeconds = opts.rangeSeconds ?? 3600;
  const q: LiveQuestion = { query: query(T0S + 1, rangeSeconds), rangeSeconds };
  const own = opts.refreshHead?.(clock);
  const poller = new LivePoller({
    transport: opts.transport ? opts.transport(clock) : scripted(clock, s),
    clock,
    wallNow: () => T0 + clock.now(),
    list,
    refreshHead: (from, to, range) => {
      heads.push([from, to, range]);
      if (own) return own(from, to, range);
      // The head count of the scripted records, as the coordinator would answer it: live's rate.
      let records = 0;
      for (const r of s.records) if (r.tMs >= from * 1000 && r.tMs < to * 1000 && r.arrivalMs <= T0 + clock.now()) records++;
      return { skipped: false, settled: Promise.resolve({ usedMs: 0, matched: { records, from, to } }) };
    },
    jumpToNow: () => jumps.push(clock.now()),
    random: () => 0.5,
  });
  poller.setQuestion(q);
  return { clock, s, list, jumps, heads, poller, q };
}

/** One record per `everyMs` between two wall times, arriving `delayMs` after its time. */
function steady(fromMs: number, toMs: number, everyMs: number, delayMs = 0, prefix = 'r'): Rec[] {
  const out: Rec[] = [];
  for (let t = fromMs; t < toMs; t += everyMs) out.push({ id: `${prefix}${t}`, tMs: t, arrivalMs: t + delayMs });
  return out;
}

function toLoaded(r: Rec): LoadedRow {
  return {
    row: { id: r.id, t: String(BigInt(r.tMs) * 1_000_000n), t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [] },
    resource: [['service.name', 'svc']],
    scope: { name: 'x', version: '', attributes: [] },
  };
}

const ids = (rows: readonly LoadedRow[]) => rows.map((r) => r.row.id);

function inTimeOrder(rows: readonly LoadedRow[]): boolean {
  for (let i = 1; i < rows.length; i++) if (BigInt(rows[i - 1]!.row.t) < BigInt(rows[i]!.row.t)) return false;
  return true;
}

const asOf = (ms: number) => new Date(ms).toISOString().slice(11, 19);

// ---------------------------------------------------------------------------

describe('late records against the fake plugin', () => {
  it('shows every record up to a minute late once, at its place by time, and leaves later ones to a refresh', async () => {
    const MINUTES = 20;
    const ctx: FakeContext = { scenario: 'default', seed: 7, nowMs: T0 };
    const fake: (c: ManualClock) => Transport = (c) => async (op, request) => {
      ctx.nowMs = T0 + c.now();
      const r = handle(request, ctx);
      if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
      const body = JSON.parse(r.body);
      expect(validateAnswer(op, body)).toEqual([]);
      return pageShape(op, body) as never;
    };
    // The list as loaded at T0: its newest page of the last hour.
    const first = handle({ op: 'rows', query: { after: T0S + 1 - 3600, before: T0S + 1, where: [] }, limit: 500, direction: 'backward' }, ctx);
    const initial = resolveRows(rowsSpec.add(rowsSpec.empty({} as RowsRequest), JSON.parse(first.body)));
    const list = new FakeList(initial);
    const { clock, poller, jumps, heads } = setup({ transport: fake, list });

    poller.setEnabled(true);
    await clock.advance(MINUTES * 60_000);
    const endMs = T0 + clock.now();

    const addedIds = ids(list.allAdded());
    expect(new Set(addedIds).size).toBe(addedIds.length);
    const initialIds = new Set(ids(initial));
    expect(addedIds.filter((id) => initialIds.has(id))).toEqual([]);

    // The truth: every record of every readable file that arrived while live ran (but for the last poll's span).
    const ds = dataset('default', 7);
    const arrived: { id: string; delayMs: number }[] = [];
    for (let svc = 0; svc < ds.spec.services; svc++)
      for (let h = Math.floor(T0 / 3_600_000) - 1; h <= Math.floor(endMs / 3_600_000); h++) {
        const b = ds.block(svc, h);
        // Files that cannot be read (corrupt, remote) are the answers' issues, not live mode's business.
        if (b.corrupt || b.remote) continue;
        for (const r of b.records)
          if (r.arrivalMs > T0 && r.arrivalMs <= endMs - 3000) arrived.push({ id: r.id, delayMs: r.arrivalMs - Number(r.t / 1_000_000n) });
      }
    const shown = new Set(addedIds);
    const late = arrived.filter((r) => r.delayMs >= 2000 && r.delayMs <= 55_000);
    const veryLate = arrived.filter((r) => r.delayMs > 60_000);
    expect(late.length).toBeGreaterThan(5);
    expect(veryLate.length).toBeGreaterThan(0);
    expect(arrived.filter((r) => r.delayMs <= 55_000 && !shown.has(r.id))).toEqual([]);
    expect(veryLate.filter((r) => shown.has(r.id))).toEqual([]);

    // Late rows went to their place: the list (its own merge) is in time order, and late rows are not at the top.
    expect(inTimeOrder(list.rows)).toBe(true);
    const lateIds = new Set(late.map((r) => r.id));
    const positions = list.rows.map((r, i) => (lateIds.has(r.row.id) ? i : -1)).filter((i) => i >= 0);
    expect(positions.some((i) => i > 0)).toBe(true);

    // A refresh (a fresh question over the range) finds the records more than a minute late.
    const fresh = new Set<string>();
    let next: unknown;
    ctx.nowMs = endMs;
    for (;;) {
      const req = { op: 'rows', query: { after: T0S - 3600, before: Math.floor(endMs / 1000) + 1, where: [] }, limit: 500, direction: 'backward', ...(next ? { next } : {}) };
      const a = JSON.parse(handle(req, ctx).body) as RowsAnswer;
      for (const r of a.rows) fresh.add(r.id);
      if (a.status.complete) break;
      next = a.status.next;
    }
    expect(veryLate.filter((r) => !fresh.has(r.id))).toEqual([]);

    // The list was never restarted, and the chart's head was counted once per poll over the poll's margin.
    expect(jumps).toEqual([]);
    const snap = poller.getSnapshot();
    expect(snap.mode).toBe('all');
    expect(heads.length).toBe(snap.polls);
    expect(heads.every(([from, to, range]) => range === 3600 && to - from >= MARGIN_S)).toBe(true);
    poller.dispose();
    expect(clock.pending()).toBe(0);
  }, 60_000);
});

describe('the margin, duplicates and the chart', () => {
  it('asks a minute before the frontier, drops the rows already held, and counts the head after each poll', async () => {
    const s = script({ records: steady(T0 - 120_000, T0 + 30_000, 1000) });
    const held = s.records.filter((r) => r.arrivalMs <= T0).reverse();
    const list = new FakeList(held.map(toLoaded));
    const { clock, poller, heads } = setup({ s, list });
    poller.setEnabled(true);
    await flush();
    expect(s.calls[0]!.request.query.after).toBe(T0S + 1 - 60);
    expect(s.calls[0]!.request.direction).toBe('backward');
    expect(heads[0]).toEqual([T0S + 1 - 60, T0S + 1, 3600]);
    await clock.advance(20_000);
    const added = ids(list.allAdded());
    expect(new Set(added).size).toBe(added.length);
    expect(added.length).toBeGreaterThan(15);
    expect(added.every((id) => !held.some((h) => h.id === id))).toBe(true);
    // Rows go to `add` oldest first.
    for (const batch of list.added) expect(inTimeOrder([...batch].reverse())).toBe(true);
    expect(heads).toHaveLength(poller.getSnapshot().polls);
    expect(heads[heads.length - 1]![1]).toBe(s.calls[s.calls.length - 1]!.request.query.before);
    poller.dispose();
  });
});

describe('where no list is shown (the services view)', () => {
  it('asks no rows and counts the heads again at each update, a minute back from the last, at the same pace', async () => {
    const s = script({ records: steady(T0 - 120_000, T0 + 30_000, 1000) });
    const list = new FakeList(s.records.filter((r) => r.arrivalMs <= T0).reverse().map(toLoaded));
    let shown = false;
    const shownList: LiveList = { ...list, current: () => (shown ? list.current() : null), loaded: list.loaded, add: list.add, replaceHead: list.replaceHead, goToHead: list.goToHead, subscribe: list.subscribe };
    const { clock, poller, heads } = setup({ s, list: shownList as FakeList });
    poller.setEnabled(true);
    await flush();
    expect(s.calls).toEqual([]);
    expect(heads).toEqual([[T0S + 1 - 60, T0S + 1, 3600]]);
    expect(poller.getSnapshot()).toMatchObject({ phase: 'waiting', upToDateAt: null });
    await clock.advance(MIN_INTERVAL_MS);
    expect(heads).toEqual([
      [T0S + 1 - 60, T0S + 1, 3600],
      [T0S + 1 - 60, T0S + 3, 3600],
    ]);
    await clock.advance(MIN_INTERVAL_MS);
    expect(heads[2]).toEqual([T0S + 3 - 60, T0S + 5, 3600]);
    expect(s.calls).toEqual([]);

    // The list shown again: it is seeded afresh and polled as before.
    shown = true;
    await clock.advance(MIN_INTERVAL_MS);
    expect(s.calls).toHaveLength(1);
    expect(s.calls[0]!.request.query.after).toBe(T0S + 1 - 60);
    poller.dispose();
    expect(clock.pending()).toBe(0);
  });
});

describe('the heartbeat and reading away from the head', () => {
  it('says "up to date as of" at each poll, counts new lines while away, and goes to the head on Show', async () => {
    const s = script({ records: steady(T0 + 1000, T0 + 60_000, 1000) });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller, jumps } = setup({ s, list });
    poller.setEnabled(true);
    expect(topLineWords(poller.getSnapshot(), asOf)?.text).toBe('Live: waiting for the newest lines');
    await clock.advance(1000);
    expect(topLineWords(poller.getSnapshot(), asOf)).toEqual({ text: 'Up to date as of 12:00:00 · no new lines yet' });
    await clock.advance(MIN_INTERVAL_MS);
    expect(topLineWords(poller.getSnapshot(), asOf)).toEqual({ text: 'Up to date as of 12:00:02' });

    // Reading older lines: rows keep coming into the list (above the view), and the line counts them.
    list.atHead = false;
    const before = list.rows.length;
    await clock.advance(20_000);
    expect(list.rows.length).toBeGreaterThan(before + 15);
    const n = poller.getSnapshot().waiting;
    expect(n).toBeGreaterThan(15);
    expect(topLineWords(poller.getSnapshot(), asOf)).toEqual({ text: `${n} new lines`, action: 'show' });
    poller.showNew();
    expect(list.goToHeadCalls).toBe(1);
    expect(poller.getSnapshot().waiting).toBe(0);
    await clock.advance(5000);
    expect(poller.getSnapshot().waiting).toBe(0);
    expect(inTimeOrder(list.rows)).toBe(true);
    expect(jumps).toEqual([]);
    poller.dispose();
  });

  it('seeds again when the list reloads a top it had let go, so the rows beyond its window come back', async () => {
    const s = script({ records: steady(T0 + 500, T0 + 40_000, 1000) });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(6000);
    const firstAdded = ids(list.allAdded());
    expect(firstAdded.length).toBeGreaterThan(4);
    // The user scrolled far down: the list let go of its top; live's rows are not added meanwhile.
    list.atHead = false;
    list.topLetGo = true;
    list.notify();
    await clock.advance(6000);
    expect(poller.getSnapshot().waiting).toBeGreaterThan(0);
    // Back up: the list reloads its top from its own window, without live's rows.
    list.set([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    list.topLetGo = false;
    list.atHead = true;
    list.notify();
    await clock.advance(1);
    const held = new Set(ids(list.rows));
    expect(firstAdded.every((id) => held.has(id))).toBe(true);
    expect(inTimeOrder(list.rows)).toBe(true);
    poller.dispose();
  });
});

/** The records arrived by now (or by the clock's `at`), newest first, as the scripted plugin orders them. */
function arrivedNewestFirst(s: Script, clock: ManualClock, at = clock.now()): string[] {
  const wall = T0 + at;
  return s.records
    .filter((r) => r.arrivalMs <= wall)
    .sort((a, b) => b.tMs - a.tMs || (a.id < b.id ? 1 : -1))
    .map((r) => r.id);
}

/** The rows are a run of the records, newest first, with no gap and no repeat. */
function expectRun(rows: readonly LoadedRow[], truth: string[]) {
  const got = ids(rows);
  const at = truth.indexOf(got[0]!);
  expect(at).toBeGreaterThanOrEqual(0);
  const want = truth.slice(at, at + got.length);
  expect(got).toEqual(want);
}

describe('the high-rate rule (Q-D25)', () => {
  it('at the head, each poll’s newest page replaces the head: no gap, no pile-up; back to every line when it fits', async () => {
    // 300 lines a second for 30 s, then one a second.
    const s = script({ records: [...steady(T0 + 1, T0 + 30_000, 3, 0, 'h'), ...steady(T0 + 30_000, T0 + 200_000, 1000, 0, 'l')] });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller, heads } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(MIN_INTERVAL_MS + 1);
    // The second poll found 600 new lines: more than a page. Its newest page is the head, not merged.
    let snap = poller.getSnapshot();
    expect(snap.mode).toBe('head');
    // The rate is the head count over its seconds, which reach back over the minute of margin: a stream that
    // began two seconds ago reads as its records over that span (about 11 a second here), not as one page's
    // burst (300 a second).
    const [from, to] = heads.at(-1)!;
    expect(to - from).toBeGreaterThan(MARGIN_S);
    expect(snap.rate).toBeGreaterThan(5);
    expect(snap.rate).toBeLessThan(20);
    expect(topLineWords(snap, asOf)?.text).toMatch(/^about 1\d lines a second: showing the newest 500 at each update; add a filter to follow every line$/);
    expect(list.replaced).toHaveLength(1);
    expect(list.rows).toHaveLength(PAGE_ROWS);
    expectRun(list.rows, arrivedNewestFirst(s, clock));
    const adds = list.added.length;
    const calls = s.calls.length;
    for (let k = 0; k < 5; k++) {
      await clock.advance(MIN_INTERVAL_MS);
      // Every update: one page in place of the head, never more than a page held, never a gap.
      expect(list.rows.length).toBeLessThanOrEqual(PAGE_ROWS);
      expectRun(list.rows, arrivedNewestFirst(s, clock));
      // The newest row at the last poll's moment, a millisecond ago.
      expect(ids(list.rows)[0]).toBe(arrivedNewestFirst(s, clock, clock.now() - 1)[0]);
    }
    snap = poller.getSnapshot();
    expect(snap.mode).toBe('head');
    expect(list.added.length).toBe(adds);
    expect(list.replaced.length).toBeGreaterThanOrEqual(6);
    // Each poll: one page, from the last poll's end (no margin).
    const headCalls = s.calls.slice(calls);
    expect(headCalls.length).toBeGreaterThanOrEqual(5);
    for (const c of headCalls) {
      expect(c.request.limit).toBe(PAGE_ROWS);
      expect(c.request.next).toBeUndefined();
      expect(c.request.query.before - c.request.query.after).toBeLessThanOrEqual(3);
    }
    // The chart's head still follows, over the margin.
    expect(heads.slice(-1)[0]![1] - heads.slice(-1)[0]![0]).toBeGreaterThanOrEqual(MARGIN_S);
    // The rate falls: back to every line, by itself; new rows are merged again and follow the last page.
    await clock.advance(30_000);
    snap = poller.getSnapshot();
    expect(snap.mode).toBe('all');
    expect(topLineWords(snap, asOf)?.text).toMatch(/^Up to date as of/);
    expect(list.added.length).toBeGreaterThan(adds);
    const replaced = list.replaced.length;
    await clock.advance(10_000);
    expect(list.replaced.length).toBe(replaced);
    expectRun(list.rows, arrivedNewestFirst(s, clock));
    expect(ids(list.rows)[0]).toBe(arrivedNewestFirst(s, clock)[0]);
    expect(new Set(ids(list.allAdded())).size).toBe(list.allAdded().length);
    poller.dispose();
  });

  it('while the user reads further down, leaves the list alone, keeps the latest page aside, and Show puts it at the head', async () => {
    const s = script({ records: [...steady(T0 + 1, T0 + 30_000, 3, 0, 'h'), ...steady(T0 + 30_000, T0 + 200_000, 1000, 0, 'l')] });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(MIN_INTERVAL_MS + 1);
    expect(poller.getSnapshot().mode).toBe('head');
    const shown = ids(list.rows);
    list.atHead = false;
    const [adds, replaced] = [list.added.length, list.replaced.length];
    await clock.advance(3 * MIN_INTERVAL_MS);
    // Nothing reaches the list; the line counts the new lines and offers Show.
    expect(ids(list.rows)).toEqual(shown);
    expect([list.added.length, list.replaced.length]).toEqual([adds, replaced]);
    const snap = poller.getSnapshot();
    expect(snap.waiting).toBeGreaterThan(1000);
    expect(topLineWords(snap, asOf)).toEqual({
      text: expect.stringMatching(/^Newer lines arrived · about \d+ lines a second: showing the newest 500 at each update; add a filter to follow every line$/),
      action: 'show',
    });
    // Show: the latest page replaces the head, then the list goes to its head.
    poller.showNew();
    expect(list.replaced.length).toBe(replaced + 1);
    expect(list.goToHeadCalls).toBe(1);
    expect(poller.getSnapshot().waiting).toBe(0);
    const truth = arrivedNewestFirst(s, clock);
    expectRun(list.rows, truth);
    // The latest page: the newest rows as of the last poll, not an earlier one.
    const lastBefore = s.calls[s.calls.length - 1]!.request.query.before;
    expect(BigInt(list.rows[0]!.row.t)).toBeGreaterThanOrEqual(BigInt(lastBefore - 2) * 1_000_000_000n);
    expect(list.rows).toHaveLength(PAGE_ROWS);
    poller.dispose();
  });

  it('a page kept aside across the switch back to every line, then shown by scrolling to the head: no gap', async () => {
    // 300 lines a second for 6 s, then one a second.
    const s = script({ records: [...steady(T0 + 1, T0 + 6000, 3, 0, 'h'), ...steady(T0 + 6000, T0 + 200_000, 1000, 0, 'l')] });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(MIN_INTERVAL_MS + 1);
    expect(poller.getSnapshot().mode).toBe('head');
    list.atHead = false;
    const shown = ids(list.rows);
    await clock.advance(30_000);
    // Every line again, but the list still waits: the rows since go to the page aside, not into the list.
    expect(poller.getSnapshot().mode).toBe('all');
    expect(ids(list.rows)).toEqual(shown);
    // The user scrolls back to the head: the page aside is shown at once.
    list.atHead = true;
    const replaced = list.replaced.length;
    list.notify();
    expect(list.replaced.length).toBe(replaced + 1);
    expect(poller.getSnapshot().waiting).toBe(0);
    expectRun(list.rows, arrivedNewestFirst(s, clock));
    expect(ids(list.rows)[0]).toBe(arrivedNewestFirst(s, clock)[0]);
    // From then on, every line is merged into the list.
    const adds = list.added.length;
    await clock.advance(5000);
    expect(list.added.length).toBeGreaterThan(adds);
    expect(list.replaced.length).toBe(replaced + 1);
    expectRun(list.rows, arrivedNewestFirst(s, clock));
    poller.dispose();
  });

  it('switches when a poll cannot catch up within its bound', async () => {
    // 6,250 rows in the first poll's margin.
    const many = script({ records: steady(T0 - 50_000, T0 + 1, 8) });
    const b = setup({ s: many });
    b.poller.setEnabled(true);
    await b.clock.advance(1000);
    expect(b.poller.getSnapshot().mode).toBe('head');
    expect(many.calls.length).toBe(10);
    // The newest page replaces the head; nothing is merged.
    expect(b.list.allAdded()).toEqual([]);
    expect(b.list.replaced).toHaveLength(1);
    expectRun(b.list.rows, arrivedNewestFirst(many, b.clock));
    expect(b.list.rows).toHaveLength(PAGE_ROWS);
    await b.clock.advance(MIN_INTERVAL_MS);
    expect(many.calls.length).toBe(11);
    b.poller.dispose();
  });
});

describe('the interval', () => {
  it('is at least two seconds and at least five times the last answer', async () => {
    const s = script({ tookMs: 100 });
    const { clock, poller } = setup({ s });
    poller.setEnabled(true);
    await flush();
    expect(s.calls).toHaveLength(1);
    await clock.advance(1999);
    expect(s.calls).toHaveLength(1);
    await clock.advance(1);
    expect(s.calls).toHaveLength(2);
    s.tookMs = 1500;
    await clock.advance(2000);
    expect(s.calls).toHaveLength(3);
    expect(poller.getSnapshot().intervalMs).toBe(7500);
    await clock.advance(7499);
    expect(s.calls).toHaveLength(3);
    await clock.advance(1);
    expect(s.calls).toHaveLength(4);
    poller.dispose();
  });

  it('never overlaps polls: the next waits for the answer', async () => {
    const s = script({ hold: true });
    const { clock, poller } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(30_000);
    expect(s.calls).toHaveLength(1);
    s.hold = false;
    s.held.shift()!();
    await clock.advance(MIN_INTERVAL_MS);
    expect(s.calls).toHaveLength(2);
    poller.dispose();
  });
});

describe('a hidden tab', () => {
  it('does not poll while hidden, and jumps to now with a notice when shown again', async () => {
    const s = script();
    const { clock, poller, jumps } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(4000);
    const before = s.calls.length;
    poller.setHidden(true);
    expect(clock.pending()).toBe(0);
    await clock.advance(5 * 60_000);
    expect(s.calls.length).toBe(before);
    expect(topLineWords(poller.getSnapshot(), asOf)).toBe(null);
    poller.setHidden(false);
    expect(jumps).toHaveLength(1);
    expect(topLineWords(poller.getSnapshot(), asOf)?.text).toBe('5 minutes without updates; showing now');
    await clock.advance(NOTICE_MS + MIN_INTERVAL_MS * 2);
    expect(s.calls.length).toBeGreaterThan(before);
    expect(poller.getSnapshot().notice).toBe(null);
    poller.dispose();
  });

  it('polls at once after a short absence, without a jump', async () => {
    const s = script();
    const { clock, poller, jumps } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(1000);
    poller.setHidden(true);
    await clock.advance(HIDDEN_JUMP_MS - 1000);
    const before = s.calls.length;
    poller.setHidden(false);
    await flush();
    expect(jumps).toHaveLength(0);
    expect(s.calls.length).toBe(before + 1);
    poller.dispose();
  });
});

describe('pause and resume, and a question changed mid-poll', () => {
  it('pause aborts the poll in flight and adds nothing; resume catches up from where it was', async () => {
    const s = script({ records: steady(T0 + 500, T0 + 40_000, 1000) });
    const { clock, poller, list } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(4000);
    const shown = list.allAdded().length;
    s.hold = true;
    await clock.advance(MIN_INTERVAL_MS);
    const inflight = s.calls[s.calls.length - 1]!;
    poller.setEnabled(false);
    expect(inflight.signal.aborted).toBe(true);
    expect(clock.pending()).toBe(0);
    expect(topLineWords(poller.getSnapshot(), asOf)).toBe(null);
    s.hold = false;
    for (const go of s.held.splice(0)) go();
    await clock.advance(20_000);
    expect(list.allAdded().length).toBe(shown);
    poller.setEnabled(true);
    await flush();
    const added = ids(list.allAdded());
    expect(added.length).toBeGreaterThan(shown + 15);
    expect(new Set(added).size).toBe(added.length);
    poller.dispose();
  });

  it('drops the answer of a poll whose question changed, and clears "N new lines"', async () => {
    const s = script({ records: steady(T0 + 500, T0 + 40_000, 1000) });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    list.atHead = false;
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(6000);
    expect(poller.getSnapshot().waiting).toBeGreaterThan(0);
    s.hold = true;
    await clock.advance(MIN_INTERVAL_MS);
    const inflight = s.calls[s.calls.length - 1]!;
    const addsBefore = list.added.length;
    list.key = 'k2';
    list.atHead = true;
    list.notify();
    expect(inflight.signal.aborted).toBe(true);
    expect(poller.getSnapshot().waiting).toBe(0);
    for (const go of s.held.splice(0)) go();
    await flush();
    expect(list.added.length).toBe(addsBefore);
    s.hold = false;
    await clock.advance(3000);
    expect(list.added.length).toBeGreaterThan(addsBefore);
    poller.dispose();
  });
});

describe('busy and failures during live', () => {
  it('says busy while the runner asks again', async () => {
    const s = script({ busy: 2, records: steady(T0 + 100, T0 + 1000, 100) });
    const { clock, poller, list } = setup({ s });
    poller.setEnabled(true);
    await flush();
    expect(topLineWords(poller.getSnapshot(), asOf)).toEqual({ text: 'Live: the plugin is busy; asking again' });
    await clock.advance(5000);
    expect(poller.getSnapshot().phase).toBe('waiting');
    expect(list.allAdded().length).toBeGreaterThan(0);
    poller.dispose();
  });

  it('keeps trying at a slower pace, says so in the top line, and recovers', async () => {
    const s = script({ failing: true });
    const { clock, poller, heads } = setup({ s });
    poller.setEnabled(true);
    await flush();
    expect(topLineWords(poller.getSnapshot(), asOf)).toMatchObject({ failed: true, text: expect.stringMatching(/^Live: an update failed\. The agent answered with an error\b.* Trying again\.$/) });
    await clock.advance(5 * 60_000);
    const snap = poller.getSnapshot();
    expect(snap.phase).toBe('failing');
    expect(snap.failures).toBeGreaterThan(1);
    expect(snap.intervalMs).toBe(MAX_FAIL_INTERVAL_MS);
    expect(topLineWords(snap, asOf)).toMatchObject({ failed: true, action: 'retry', text: expect.stringMatching(/Trying every 60 s\.$/) });
    expect(heads).toEqual([]);
    s.failing = false;
    poller.retryNow();
    await flush();
    expect(poller.getSnapshot()).toMatchObject({ phase: 'waiting', failures: 0, intervalMs: MIN_INTERVAL_MS });
    expect(heads).toHaveLength(1);
    poller.dispose();
  });
});

describe('a refused question', () => {
  it('stops asking while the agent refuses the query, says so, and starts again for a changed question', async () => {
    let calls = 0;
    const refusing: Transport = () => {
      calls++;
      return Promise.reject(new ApiError({ kind: 'rejected', error: { code: 'invalid_regex', message: 'bad', at: '/query/where/0/value' } }));
    };
    const list = new FakeList();
    const { clock, poller } = setup({ transport: () => refusing, list });
    poller.setEnabled(true);
    await flush();
    expect(poller.getSnapshot().phase).toBe('refused');
    expect(topLineWords(poller.getSnapshot(), asOf)).toEqual({ text: 'Live: waiting, because the agent refuses the query (the query bar says why).', failed: true });
    await clock.advance(60_000);
    expect(calls).toBe(1);

    // The query changed: the new list wakes live, which asks again.
    list.key = 'k2';
    list.notify();
    await clock.advance(0);
    expect(calls).toBe(2);
    poller.dispose();
  });
});

describe('a tab left open', () => {
  it('leaves no timer or listener behind, and never restarts the list', async () => {
    const s = script({ records: steady(T0, T0 + 3600_000, 500) });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller, jumps } = setup({ s, list, rangeSeconds: 900 });
    poller.setEnabled(true);
    await clock.advance(10 * 60_000);
    expect(jumps).toEqual([]);
    expect(list.rows.length).toBe(1 + 1201);
    expect(clock.pending()).toBeLessThanOrEqual(1);
    poller.setEnabled(false);
    expect(clock.pending()).toBe(0);
    poller.setEnabled(true);
    poller.setEnabled(false);
    poller.setEnabled(true);
    expect(list.listeners.size).toBe(1);
    poller.dispose();
    expect(clock.pending()).toBe(0);
    expect(list.listeners.size).toBe(0);
  });
});

describe('an agent slower than live pace (head counts that take 5 s)', () => {
  const TL = { timeline: { step: 1, origin: 0 } };
  const SLOW_MS = 5000;

  /** The page's coordinator over a `stats` transport whose head counts answer `SLOW_MS` later on the clock. */
  function slowCoordinator(clock: ManualClock) {
    const heads: { request: StatsRequest; signal: AbortSignal; sentAt: number }[] = [];
    let first = true;
    const transport = ((_op: string, request: StatsRequest, signal: AbortSignal) =>
      new Promise((resolve, reject) => {
        const a: StatsAnswer = {
          status: { complete: true, covered: { after: request.query.after, before: request.query.before }, settled_before: 0 },
          timeline: { step: 1, origin: 0, buckets: [{ start: request.query.before - 1, end: request.query.before, count: 1 }] },
        };
        signal.addEventListener('abort', () => reject(new ApiError({ kind: 'aborted' })), { once: true });
        // The question's own first count answers at once; every head count takes 5 s.
        if (first) {
          first = false;
          return resolve(a);
        }
        heads.push({ request, signal, sentAt: clock.now() });
        clock.setTimeout(() => resolve(a), SLOW_MS);
      })) as unknown as Transport;
    const c = new StatsCoordinator({ transport, clock, publishOutcome: false, pageNow: () => T0 + clock.now() });
    c.setQuery(query(T0S + 1, 3600));
    c.register(TL);
    return { c, heads };
  }

  it('where no list is shown, each update waits for its answer and the next follows at 5 × its time', async () => {
    let slow!: ReturnType<typeof slowCoordinator>;
    const { clock, poller } = setup({
      list: { ...new FakeList(), current: () => null } as unknown as FakeList,
      refreshHead: (clk) => {
        slow = slowCoordinator(clk);
        return (from, to, range) => slow.c.refreshHead(from, to, range);
      },
    });
    await flush();
    poller.setEnabled(true);
    await flush();
    expect(slow.heads).toHaveLength(1);
    expect(poller.getSnapshot().phase).toBe('polling');
    // No update while the first is unanswered, so nothing is aborted.
    await clock.advance(SLOW_MS - 1);
    expect(slow.heads).toHaveLength(1);
    await clock.advance(1);
    expect(slow.c.view<TimelineAnswer>(sectionKey(TL)).head).toMatchObject({ at: T0 + SLOW_MS, state: { kind: 'complete' } });
    expect(poller.getSnapshot()).toMatchObject({ phase: 'waiting', intervalMs: 5 * SLOW_MS, lastTookMs: SLOW_MS });
    await clock.advance(5 * SLOW_MS - 1);
    expect(slow.heads).toHaveLength(1);
    await clock.advance(1);
    expect(slow.heads.map((h) => h.sentAt)).toEqual([0, 6 * SLOW_MS]);
    expect(slow.heads[1]!.request.query).toMatchObject({ after: T0S + 1 - MARGIN_S, before: T0S + 6 * 5 + 1 });
    expect(slow.heads.some((h) => h.signal.aborted)).toBe(false);
    poller.dispose();
    expect(clock.pending()).toBe(1);
    await clock.advance(SLOW_MS);
    expect(clock.pending()).toBe(0);
  });

  it('in the list, polls keep their pace; a head count still in flight is skipped, and the next reaches back', async () => {
    const s = script({ records: steady(T0 - 120_000, T0 + 30_000, 1000) });
    const list = new FakeList(s.records.filter((r) => r.arrivalMs <= T0).reverse().map(toLoaded));
    let slow!: ReturnType<typeof slowCoordinator>;
    const { clock, poller, heads } = setup({
      s,
      list,
      refreshHead: (clk) => {
        slow = slowCoordinator(clk);
        return (from, to, range) => slow.c.refreshHead(from, to, range);
      },
    });
    await flush();
    poller.setEnabled(true);
    await clock.advance(12_000);
    // Rows are polled at their own pace (2 s: the scripted answers take 50 ms).
    expect(s.calls.map((c) => c.request.query.before)).toEqual([0, 2, 4, 6, 8, 10, 12].map((x) => T0S + 1 + x));
    // The poller asked after every poll; the coordinator sent at 0, then at the first poll after each answer.
    expect(heads).toHaveLength(7);
    expect(slow.heads.map((h) => h.sentAt)).toEqual([0, 6000, 12_000]);
    // The count at 6 s reaches back to where the one skipped at 2 s would have started.
    expect(slow.heads[1]!.request.query).toEqual({ ...query(T0S + 7, 0), after: T0S + 1 - MARGIN_S });
    expect(slow.heads.some((h) => h.signal.aborted)).toBe(false);
    poller.dispose();
  });
});

describe('the rate live shows', () => {
  it('is the head count over its seconds, not a page of rows', () => {
    expect(headRate({ records: 9000, from: 100, to: 130 })).toBe(300);
    expect(headRate({ records: 5, from: 100, to: 100 })).toBeNull();
  });
});
