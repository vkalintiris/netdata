// The live loop with a manual clock: late records against the fake plugin's moving clock, no duplicates,
// the bounds, the hidden tab, the adaptive interval, pause and resume, a question changed mid-poll, busy
// and failures, and nothing left running after it stops.

import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from '../../api/client';
import type { Clock } from '../../api/parts';
import { validateAnswer } from '../../api/validate';
import type { Query, RowsAnswer, RowsRequest } from '../../api/wire';
import { dataset } from '../../fake/data';
import { handle, type FakeContext } from '../../fake/plugin';
import { resolveRows, type LoadedRow } from '../../state/rows';
import { rowsSpec } from '../../api/parts';
import {
  HIDDEN_JUMP_MS,
  LivePoller,
  MAX_BUFFER,
  MAX_FAIL_INTERVAL_MS,
  MAX_POLL_ROWS,
  MIN_INTERVAL_MS,
  NOTICE_MS,
  type LiveList,
  type LiveQuestion,
} from './poller';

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

class FakeList implements LiveList {
  key = 'k1';
  rows: LoadedRow[] = [];
  atHead = true;
  added: LoadedRow[][] = [];
  goToHeadCalls = 0;
  private ids = new Set<string>();
  readonly listeners = new Set<() => void>();
  constructor(rows: LoadedRow[] = []) {
    this.set(rows);
  }
  set(rows: LoadedRow[]): void {
    this.rows = rows;
    this.ids = new Set(rows.map((r) => r.row.id));
  }
  current = () => ({ key: this.key, head: this.rows[0] ?? null, atHead: this.atHead });
  loaded = (key: string) => (key === this.key ? this.rows : null);
  holds = (id: string) => this.ids.has(id);
  addAtHead = (rows: readonly LoadedRow[]) => {
    // No dedupe here, unlike the real list: a duplicate from live must show in the test.
    this.added.push([...rows]);
    this.set([...rows, ...this.rows]);
    return rows.length;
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
          ...(complete ? {} : { next: { offset: offset + page.length } }),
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

const query = (before: number, extra: Partial<Query> = {}): Query => ({ after: before - 90 * DAY, before, where: [], ...extra });

function setup(opts: { transport?: (c: ManualClock) => Transport; s?: Script; list?: FakeList; rangeSeconds?: number } = {}) {
  const clock = new ManualClock();
  const s = opts.s ?? script();
  const list = opts.list ?? new FakeList();
  const jumps: number[] = [];
  const rangeSeconds = opts.rangeSeconds ?? 90 * DAY;
  const q: LiveQuestion = { query: { ...query(T0S + 1), after: T0S + 1 - rangeSeconds }, rangeSeconds, resolvedAt: T0 };
  const poller = new LivePoller({
    transport: opts.transport ? opts.transport(clock) : scripted(clock, s),
    clock,
    wallNow: () => T0 + clock.now(),
    list,
    jumpToNow: () => jumps.push(clock.now()),
    random: () => 0.5,
  });
  poller.setQuestion(q);
  return { clock, s, list, jumps, poller, q };
}

/** One record per `everyMs` between two wall times, arriving `delayMs` after its time. */
function steady(fromMs: number, toMs: number, everyMs: number, delayMs = 0, prefix = 'r'): Rec[] {
  const out: Rec[] = [];
  for (let t = fromMs; t < toMs; t += everyMs) out.push({ id: `${prefix}${t}`, tMs: t, arrivalMs: t + delayMs });
  return out;
}

const ids = (rows: readonly LoadedRow[]) => rows.map((r) => r.row.id);

// ---------------------------------------------------------------------------

describe('late records against the fake plugin', () => {
  it('shows every record up to a minute late once, and leaves later ones to a refresh', async () => {
    const MINUTES = 20;
    const ctx: FakeContext = { scenario: 'default', seed: 7, nowMs: T0 };
    const fake: (c: ManualClock) => Transport = (c) => async (op, request) => {
      ctx.nowMs = T0 + c.now();
      const r = handle(request, ctx);
      if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
      const body = JSON.parse(r.body);
      expect(validateAnswer(op, body)).toEqual([]);
      return body;
    };
    // The list as loaded at T0: its newest page of the last hour.
    const first = handle({ op: 'rows', query: { after: T0S + 1 - 3600, before: T0S + 1, where: [] }, limit: 500, direction: 'backward' }, ctx);
    const initial = resolveRows(rowsSpec.add(rowsSpec.empty({} as RowsRequest), JSON.parse(first.body)));
    const list = new FakeList(initial);
    const { clock, poller } = setup({ transport: fake, list });

    poller.setEnabled(true);
    await clock.advance(MINUTES * 60_000);
    const endMs = T0 + clock.now();

    const added = list.allAdded();
    const addedIds = ids(added);
    expect(new Set(addedIds).size).toBe(addedIds.length);
    const initialIds = new Set(ids(initial));
    expect(addedIds.filter((id) => initialIds.has(id))).toEqual([]);

    // The truth: every record of every service that arrived while live ran (but for the last poll's span).
    const ds = dataset('default', 7);
    const arrived: { id: string; delayMs: number }[] = [];
    for (let svc = 0; svc < ds.spec.services; svc++)
      for (let h = Math.floor(T0 / 3_600_000) - 1; h <= Math.floor(endMs / 3_600_000); h++)
        // Files that cannot be read (corrupt, remote) are the answers' issues, not live mode's business.
        for (const r of ds.block(svc, h).corrupt || ds.block(svc, h).remote ? [] : ds.block(svc, h).records)
          if (r.arrivalMs > T0 && r.arrivalMs <= endMs - 3000) arrived.push({ id: r.id, delayMs: r.arrivalMs - Number(r.t / 1_000_000n) });
    const shown = new Set(addedIds);
    const late = arrived.filter((r) => r.delayMs >= 2000 && r.delayMs <= 55_000);
    const veryLate = arrived.filter((r) => r.delayMs > 60_000);
    expect(late.length).toBeGreaterThan(5);
    expect(veryLate.length).toBeGreaterThan(0);
    // Every record up to a minute late appears, the late ones included.
    expect(arrived.filter((r) => r.delayMs <= 55_000 && !shown.has(r.id))).toEqual([]);
    // Later than the margin: not shown by live mode...
    expect(veryLate.filter((r) => shown.has(r.id))).toEqual([]);
    // ...but a refresh (a fresh question over the range) finds them.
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

    // Rows only at the head, newest first within each delivery.
    for (const batch of list.added)
      for (let i = 1; i < batch.length; i++) expect(BigInt(batch[i - 1]!.row.t) >= BigInt(batch[i]!.row.t)).toBe(true);
    poller.dispose();
    expect(clock.pending()).toBe(0);
  }, 60_000);
});

describe('the margin and duplicates', () => {
  it('asks a minute before the frontier and drops the rows already held', async () => {
    const s = script({ records: steady(T0 - 120_000, T0 + 30_000, 1000) });
    // The list holds what had arrived at T0.
    const held = s.records.filter((r) => r.arrivalMs <= T0).reverse();
    const list = new FakeList(held.map(toLoaded));
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await flush();
    expect(s.calls[0]!.request.query.after).toBe(T0S + 1 - 60);
    expect(s.calls[0]!.request.direction).toBe('backward');
    await clock.advance(20_000);
    const added = ids(list.allAdded());
    expect(new Set(added).size).toBe(added.length);
    expect(added.length).toBeGreaterThan(15);
    expect(added.every((id) => !held.some((h) => h.id === id))).toBe(true);
    poller.dispose();
  });
});

function toLoaded(r: Rec): LoadedRow {
  return {
    row: { id: r.id, t: String(BigInt(r.tMs) * 1_000_000n), t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [] },
    resource: [['service.name', 'svc']],
    scope: { name: 'x', version: '', attributes: [] },
  };
}

describe('reading away from the head', () => {
  it('keeps new rows behind "N new lines" and adds them, newest first, on click', async () => {
    const s = script({ records: steady(T0 + 1000, T0 + 60_000, 1000) });
    const list = new FakeList();
    list.atHead = false;
    list.set([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(30_000);
    expect(list.added).toEqual([]);
    const n = poller.getSnapshot().buffered;
    expect(n).toBeGreaterThan(20);
    poller.showNew();
    expect(list.added).toHaveLength(1);
    expect(list.added[0]).toHaveLength(n);
    expect(BigInt(list.added[0]![0]!.row.t) > BigInt(list.added[0]![n - 1]!.row.t)).toBe(true);
    expect(list.goToHeadCalls).toBe(1);
    expect(poller.getSnapshot().buffered).toBe(0);
    // Back at the head, the next rows go straight in.
    await clock.advance(5000);
    expect(list.added.length).toBeGreaterThan(1);
    expect(poller.getSnapshot().buffered).toBe(0);
    poller.dispose();
  });

  it('drops the buffer beyond its bound and offers a jump instead', async () => {
    // 50 new rows a second: each poll (a minute's margin and the time since) stays under its own bound of
    // 5,000 rows, while the buffer passes 5,000 after about 100 seconds.
    const s = script({ records: steady(T0 + 1, T0 + 300_000, 20) });
    const list = new FakeList([toLoaded({ id: 'old', tMs: T0 - 5000, arrivalMs: T0 - 5000 })]);
    list.atHead = false;
    const { clock, poller, jumps } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(90_000);
    expect(poller.getSnapshot().buffered).toBeGreaterThan(4000);
    expect(poller.getSnapshot().many).toBe(false);
    await clock.advance(20_000);
    const snap = poller.getSnapshot();
    expect(snap.many).toBe(true);
    expect(snap.buffered).toBe(0);
    expect(snap.phase).toBe('behind');
    const calls = s.calls.length;
    await clock.advance(20_000);
    expect(s.calls.length).toBe(calls);
    expect(MAX_BUFFER).toBe(5000);
    poller.showNew();
    expect(jumps).toHaveLength(1);
    expect(poller.getSnapshot().many).toBe(false);
    poller.dispose();
  });

  it('pages a full poll until caught up, and stops at the bound instead of leaving a hole', async () => {
    // 1,200 new rows: three pages in one poll.
    const s = script({ records: steady(T0 - 1200, T0 + 1, 1, 1200) });
    const { clock, poller, list } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(MIN_INTERVAL_MS + 1);
    expect(list.allAdded().length).toBe(1201);
    expect(s.calls.length).toBe(3 + 1);
    expect(s.calls[1]!.request.next).toBeUndefined();
    expect(s.calls[2]!.request.next).toEqual({ offset: 500 });
    poller.dispose();

    const many = script({ records: steady(T0 - 50_000, T0 + 1, 8) });
    const b = setup({ s: many });
    b.poller.setEnabled(true);
    await b.clock.advance(1000);
    expect(b.list.added).toEqual([]);
    expect(b.poller.getSnapshot()).toMatchObject({ phase: 'behind', many: true });
    expect(many.calls.length).toBe(MAX_POLL_ROWS / 500);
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
    expect(poller.getSnapshot().phase).toBe('hidden');
    poller.setHidden(false);
    expect(jumps).toHaveLength(1);
    expect(poller.getSnapshot().notice).toBe('5 minutes without updates; showing now');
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
    s.hold = false;
    for (const go of s.held.splice(0)) go();
    await clock.advance(20_000);
    expect(list.allAdded().length).toBe(shown);
    expect(poller.getSnapshot().phase).toBe('off');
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
    expect(poller.getSnapshot().buffered).toBeGreaterThan(0);
    s.hold = true;
    await clock.advance(MIN_INTERVAL_MS);
    const inflight = s.calls[s.calls.length - 1]!;
    list.key = 'k2';
    list.atHead = true;
    list.notify();
    expect(inflight.signal.aborted).toBe(true);
    expect(poller.getSnapshot().buffered).toBe(0);
    for (const go of s.held.splice(0)) go();
    await flush();
    expect(list.added).toEqual([]);
    // The new question is seeded from its own list, and its rows follow.
    s.hold = false;
    await clock.advance(3000);
    expect(list.added.length).toBeGreaterThan(0);
    poller.dispose();
  });
});

describe('busy and failures during live', () => {
  it('says busy while the runner asks again', async () => {
    const s = script({ busy: 2, records: steady(T0 + 100, T0 + 1000, 100) });
    const { clock, poller, list } = setup({ s });
    poller.setEnabled(true);
    await flush();
    expect(poller.getSnapshot().phase).toBe('busy');
    await clock.advance(5000);
    expect(poller.getSnapshot().phase).toBe('waiting');
    expect(list.allAdded().length).toBeGreaterThan(0);
    poller.dispose();
  });

  it('keeps trying at a slower pace, says so, and recovers', async () => {
    const s = script({ failing: true });
    const { clock, poller } = setup({ s });
    poller.setEnabled(true);
    await flush();
    expect(poller.getSnapshot().phase).toBe('retrying');
    // The runner's own attempts, then live's slower polls.
    await clock.advance(5 * 60_000);
    const snap = poller.getSnapshot();
    expect(snap.phase).toBe('failing');
    expect(snap.failures).toBeGreaterThan(1);
    expect(snap.intervalMs).toBe(MAX_FAIL_INTERVAL_MS);
    expect(snap.message).toMatch(/500/);
    s.failing = false;
    await clock.advance(MAX_FAIL_INTERVAL_MS + 1000);
    expect(poller.getSnapshot()).toMatchObject({ phase: 'waiting', failures: 0, intervalMs: MIN_INTERVAL_MS });
    poller.dispose();
  });
});

describe('the sliding range and the list letting go of its top', () => {
  it('resolves a short range again once a minute while at the head, and not while reading below it', async () => {
    const { clock, poller, jumps, list } = setup({ rangeSeconds: 3600 });
    poller.setEnabled(true);
    await clock.advance(59_000);
    expect(jumps).toHaveLength(0);
    await clock.advance(3000);
    expect(jumps).toHaveLength(1);
    // The question's new `resolvedAt` arrives a render later; no second jump meanwhile.
    await clock.advance(10_000);
    expect(jumps).toHaveLength(1);
    list.atHead = false;
    await clock.advance(120_000);
    expect(jumps).toHaveLength(1);
    poller.dispose();
  });

  it('starts from now when the list no longer holds the rows live added at its top', async () => {
    const s = script({ records: steady(T0 + 500, T0 + 40_000, 1000) });
    const { clock, poller, list, jumps } = setup({ s });
    poller.setEnabled(true);
    await clock.advance(4000);
    expect(list.added.length).toBeGreaterThan(0);
    // The user scrolled far down, the list let go of its top and loaded the window's top again.
    list.set([toLoaded({ id: 'x', tMs: T0 - 1000, arrivalMs: T0 - 1000 })]);
    await clock.advance(MIN_INTERVAL_MS);
    expect(jumps).toHaveLength(1);
    poller.dispose();
  });
});

describe('a tab left open', () => {
  it('leaves no timer or listener behind, and holds nothing after it stops', async () => {
    const s = script({ records: steady(T0, T0 + 3600_000, 500) });
    const list = new FakeList();
    list.atHead = false;
    const { clock, poller } = setup({ s, list });
    poller.setEnabled(true);
    await clock.advance(10 * 60_000);
    // The buffer is bounded: past 5,000 it is dropped.
    expect(poller.getSnapshot().buffered).toBeLessThanOrEqual(MAX_BUFFER);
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
