import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from './client';
import {
  MAX_ATTEMPTS,
  busyDelay,
  retryDelay,
  singleCall,
  PartsRunner,
  SettledCache,
  questionKey,
  rowsSpec,
  statsSpec,
  forgetRows,
  mergeIssues,
  type Clock,
  type PartOp,
  type PartSpec,
} from './parts';
import { statsFromWire, type Answers, type Bucket, type BusyAnswer, type Query, type Requests, type RowsAnswer, type StatsAnswer, type Status } from './wire';

// ---------------------------------------------------------------------------
// A clock that moves only when told, and a transport whose answers the test gives.

class ManualClock implements Clock {
  t = 0;
  private timers: { at: number; fn: () => void; id: number }[] = [];
  private nextId = 1;
  now = () => this.t;
  setTimeout = (fn: () => void, ms: number) => {
    const id = this.nextId++;
    this.timers.push({ at: this.t + ms, fn, id });
    return id;
  };
  clearTimeout = (id: unknown) => {
    this.timers = this.timers.filter((x) => x.id !== id);
  };
  pending() {
    return this.timers.length;
  }
  /** Moves time on, firing due timers in order. */
  advance(ms: number) {
    const end = this.t + ms;
    for (;;) {
      this.timers.sort((a, b) => a.at - b.at);
      const due = this.timers[0];
      if (!due || due.at > end) break;
      this.timers.shift();
      this.t = due.at;
      due.fn();
    }
    this.t = end;
  }
}

interface Call {
  op: string;
  request: Record<string, unknown>;
  signal: AbortSignal;
  answer(a: unknown, tookMs?: number): Promise<void>;
  fail(e: unknown, tookMs?: number): Promise<void>;
}

function scripted(clock: ManualClock) {
  const calls: Call[] = [];
  const transport: Transport = (op, request, signal) =>
    new Promise((resolve, reject) => {
      calls.push({
        op,
        request: request as unknown as Record<string, unknown>,
        signal,
        answer: async (a, tookMs = 0) => {
          clock.t += tookMs;
          resolve(a as Answers[typeof op] | BusyAnswer);
          await settle();
        },
        fail: async (e, tookMs = 0) => {
          clock.t += tookMs;
          reject(e);
          await settle();
        },
      });
    });
  return { calls, transport };
}

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

function setup<O extends PartOp, Acc>(spec: PartSpec<O, Acc>, opts: { cache?: SettledCache; random?: () => number } = {}) {
  const clock = new ManualClock();
  const { calls, transport } = scripted(clock);
  const runner = new PartsRunner(spec, { transport, clock, random: opts.random ?? (() => 0.5), cache: opts.cache });
  return { clock, calls, runner, last: () => calls[calls.length - 1]! };
}

// ---------------------------------------------------------------------------
// Answers

const QUERY: Query = { after: 1000, before: 2000, where: [] };
const SETTLED = 1500;

const statsRequest = (q: Partial<Query> = {}): Requests['stats'] => ({
  op: 'stats',
  query: { ...QUERY, ...q },
  timeline: { step: 100, origin: 0, by: 'level' },
  values: [{ key: 'k' }],
});

function status(after: number, before: number, complete: boolean, extra: Partial<Status> = {}): Status {
  return {
    complete,
    covered: { after, before },
    ...(complete ? {} : { next: { v: 1, edge: after } }),
    settled_before: SETTLED,
    ...extra,
  };
}

/** One part of stats: per bucket, `info` and `error` counts; values of `k`. */
function statsPart(after: number, before: number, complete: boolean, extra: Partial<Status> = {}): StatsAnswer {
  const buckets = [];
  for (let s = Math.floor(after / 100) * 100; s < before; s += 100)
    buckets.push({ start: s, end: s + 100, count: 3, by: [['info', 2], ['error', 1]] as [string, number][] });
  return {
    timeline: { step: 100, origin: 0, by: 'level', buckets },
    values: [{ key: 'k', countable: true, matches: 3, null: 1, values: [['a', 1], ['b', 1]], truncated: false }],
    status: status(after, before, complete, extra),
  };
}

const busy = (ms = 200): BusyAnswer => ({ status: { busy: true, retry_after_ms: ms } });

// ---------------------------------------------------------------------------

describe('question identity', () => {
  it('is the request without its continuation, whatever the order of keys', () => {
    const a = statsRequest();
    const b = { ...statsRequest(), next: { v: 1, edge: 5 } };
    const c = { values: a.values, timeline: a.timeline, query: a.query, op: 'stats' as const };
    expect(questionKey('stats', a)).toBe(questionKey('stats', b));
    expect(questionKey('stats', a)).toBe(questionKey('stats', c));
    expect(questionKey('stats', a)).not.toBe(questionKey('stats', statsRequest({ before: 2001 })));
  });
});

describe('adding parts', () => {
  it('adds stats buckets per bucket and series, and values per key and value', async () => {
    const { runner, last } = setup(statsSpec);
    runner.ask(statsRequest());
    // Two parts sharing the bucket at 1500: its counts add.
    await last().answer(statsPart(1550, 2000, false));
    await last().answer(statsPart(1000, 1550, true));
    const s = runner.getSnapshot();
    expect(s.state).toEqual({ kind: 'complete' });
    expect(s.data!.timeline!.buckets.find((b) => b.start === 1500)).toEqual({
      start: 1500,
      end: 1600,
      count: 6,
      by: [['info', 4], ['error', 2]],
    });
    expect(s.data!.timeline!.buckets.reduce((n, b) => n + b.count, 0)).toBe(11 * 3);
    expect(s.data!.values).toEqual([
      { key: 'k', countable: true, matches: 6, null: 2, values: [['a', 2], ['b', 2]], truncated: false, uncountableParts: 0, distinctAtLeast: 0, uncounted: 0 },
    ]);
    expect(s.coveredFraction).toBe(1);
  });

  it('merges parts by series name (R10): positions differ between parts, and two long values cut to one text are one', () => {
    const long = 'x'.repeat(256);
    let acc = statsSpec.empty(statsRequest());
    // Each answer names its own series; the second lists them in another order, and its cut text came from
    // other long values that share the first 256 bytes.
    acc = statsSpec.add(
      acc,
      statsFromWire({
        timeline: { step: 100, origin: 0, by: 'level', series: ['a', long, null], cut: [1], buckets: [{ start: 1900, end: 2000, count: 6, by: [[0, 1], [1, 3], [2, 2]] }] },
        values: [{ key: 'k', countable: true, matches: 4, null: 0, values: [[long, 3], ['a', 1]], truncated: false, cut: [0] }],
        status: status(1900, 2000, false),
      }),
    );
    acc = statsSpec.add(
      acc,
      statsFromWire({
        timeline: { step: 100, origin: 0, by: 'level', series: [long, 'a'], buckets: [{ start: 1800, end: 1900, count: 5, by: [[0, 1], [1, 4]] }] },
        values: [{ key: 'k', countable: true, matches: 5, null: 0, values: [['a', 4], [long, 1]], truncated: false }],
        status: status(1800, 1900, true),
      }),
    );
    expect(acc.timeline!.buckets.map((b) => b.by)).toEqual([
      [['a', 4], [long, 1]],
      [[long, 3], [null, 2], ['a', 1]],
    ]);
    expect(acc.timeline!.cut).toEqual([long]);
    expect(acc.values).toEqual([{ key: 'k', countable: true, matches: 9, null: 0, values: [['a', 5], [long, 4]], truncated: false, cut: [long], uncountableParts: 0, distinctAtLeast: 0, uncounted: 0 }]);
  });

  it('merges truncated and countable; the records of a call that could not count the key stay in matches', () => {
    const uncounted = (records: number) => ({ issues: [{ kind: 'uncounted' as const, section: 'values' as const, key: 'k', records, files: 1 }] });
    let acc = statsSpec.empty(statsRequest());
    acc = statsSpec.add(acc, { values: [{ key: 'k', countable: true, matches: 2, null: 0, values: [['a', 2]], truncated: false }], status: status(1500, 2000, false) });
    acc = statsSpec.add(acc, { values: [{ key: 'k', countable: false, distinct_at_least: 1200 }], status: status(1200, 1500, false, uncounted(4)) });
    acc = statsSpec.add(acc, { values: [{ key: 'k', countable: true, matches: 1, null: 1, values: [], truncated: true }], status: status(1000, 1200, true) });
    expect(acc.values).toEqual([
      { key: 'k', countable: true, matches: 7, null: 1, values: [['a', 2]], truncated: true, uncountableParts: 1, distinctAtLeast: 1200, uncounted: 4 },
    ]);

    // Not countable first: the merged value keeps its calls and records until one counts it.
    let b = statsSpec.empty(statsRequest());
    b = statsSpec.add(b, { values: [{ key: 'k', countable: false, distinct_at_least: 900 }], status: status(1600, 2000, false, uncounted(3)) });
    b = statsSpec.add(b, { values: [{ key: 'k', countable: false, distinct_at_least: 1500 }], status: status(1500, 1600, false, uncounted(2)) });
    expect(b.values).toEqual([{ key: 'k', countable: false, distinct_at_least: 1500, uncountableParts: 2, uncounted: 5 }]);
    // A call that counts some files and not others: its uncounted records are already in its `matches`.
    b = statsSpec.add(b, { values: [{ key: 'k', countable: true, matches: 6, null: 1, values: [['a', 4]], truncated: false }], status: status(1000, 1500, true, uncounted(1)) });
    expect(b.values).toEqual([
      { key: 'k', countable: true, matches: 11, null: 1, values: [['a', 4]], truncated: false, uncountableParts: 2, distinctAtLeast: 1500, uncounted: 6 },
    ]);
    // For a field of one value per record: the values, "no value" and the uncounted records make `matches`.
    const v = b.values[0]!;
    expect(v.countable && v.values.reduce((n, [, c]) => n + c, 0) + v.null + v.uncounted).toBe(v.countable && v.matches);
  });

  it('adds unlisted and uncounted per bucket, like the counts', () => {
    const tl = (b: Omit<Bucket, 'start' | 'end'>) => ({ timeline: { step: 100, origin: 0, by: 'level', buckets: [{ start: 1500, end: 1600, ...b }] } });
    let acc = statsSpec.empty(statsRequest());
    acc = statsSpec.add(acc, { ...tl({ count: 5, by: [['info', 3]], unlisted: 2 }), status: status(1500, 2000, false) });
    acc = statsSpec.add(acc, { ...tl({ count: 4, by: [['info', 1]], unlisted: 1, uncounted: 2 }), status: status(1000, 1500, true) });
    expect(acc.timeline!.buckets).toEqual([{ start: 1500, end: 1600, count: 9, by: [['info', 4]], unlisted: 3, uncounted: 2 }]);
  });

  it('adds the pieces of a slot by slot, not by start: a slot two calls share comes clipped in two pieces', () => {
    const req: Requests['stats'] = { op: 'stats', query: { ...QUERY, after: -95, before: 40 }, timeline: { step: 10, origin: -5, by: 'k' } };
    const part = (after: number, before: number, buckets: Bucket[], complete: boolean): StatsAnswer => ({
      timeline: { step: 10, origin: -5, by: 'k', buckets },
      status: status(after, before, complete),
    });
    let acc = statsSpec.empty(req);
    // Slot [-5, 5) split at 2, slot [-45, -35) split at -42; zero-count slots are left out by the plugin.
    acc = statsSpec.add(acc, part(2, 40, [{ start: 2, end: 5, count: 2, by: [['a', 2]] }, { start: 25, end: 35, count: 1, by: [[null, 1]] }], false));
    acc = statsSpec.add(acc, part(-42, 2, [{ start: -42, end: -35, count: 1, by: [['b', 1]] }, { start: -5, end: 2, count: 3, by: [['b', 2], [null, 1]] }], false));
    acc = statsSpec.add(acc, part(-95, -42, [{ start: -45, end: -42, count: 4, by: [['a', 4]] }], true));
    expect(acc.timeline!.buckets).toEqual([
      { start: -45, end: -35, count: 5, by: [['a', 4], ['b', 1]] },
      { start: -5, end: 5, count: 5, by: [['a', 2], ['b', 2], [null, 1]] },
      { start: 25, end: 35, count: 1, by: [[null, 1]] },
    ]);
  });

  it('keeps every slot accounted for when a value is listed in one call and unlisted in another', () => {
    const req: Requests['stats'] = { op: 'stats', query: { ...QUERY, after: 0, before: 100 }, timeline: { step: 100, origin: 0, by: 'k' } };
    let acc = statsSpec.empty(req);
    // The first call lists `x`; the second had more than 200 values and left `x` unlisted.
    acc = statsSpec.add(acc, { timeline: { step: 100, origin: 0, by: 'k', buckets: [{ start: 50, end: 100, count: 6, by: [['x', 3], [null, 1]], uncounted: 2 }] }, status: status(50, 100, false) });
    acc = statsSpec.add(acc, { timeline: { step: 100, origin: 0, by: 'k', buckets: [{ start: 0, end: 50, count: 9, by: [['y', 4]], unlisted: 5 }] }, status: status(0, 50, true) });
    const [b] = acc.timeline!.buckets;
    expect(b).toEqual({ start: 0, end: 100, count: 15, by: [['y', 4], ['x', 3], [null, 1]], uncounted: 2, unlisted: 5 });
    expect(b!.by!.reduce((n, [, c]) => n + c, 0) + b!.uncounted! + b!.unlisted!).toBe(b!.count);
  });

  it('adds issues per kind, key and section: uncounted records add, its files keep the largest call', () => {
    const u = (section: 'timeline' | 'values', records: number, files: number) => ({ kind: 'uncounted' as const, section, key: 'k', records, files });
    expect(
      mergeIssues(
        [u('timeline', 10, 2), u('values', 7, 1), { kind: 'source_failed', files: 1 }],
        [u('timeline', 5, 3), u('values', 1, 1), { kind: 'source_failed', files: 2 }],
      ),
    ).toEqual([u('timeline', 15, 3), u('values', 8, 1), { kind: 'source_failed', files: 3 }]);
  });

  it('appends rows in page order and re-indexes resources and scopes', async () => {
    const { runner, last } = setup(rowsSpec);
    const resA = [['service.name', 'a']] as [string, string][];
    const resB = [['service.name', 'b']] as [string, string][];
    const scope = { name: 's', version: '', attributes: [] };
    const row = (id: string, resource: number) => ({ id, t: '1', t_source: 'record' as const, resource, scope: 0, level: 'info' as const, fields: [] });
    runner.ask({ op: 'rows', query: QUERY, limit: 4, direction: 'backward' });
    const p1: RowsAnswer = { rows: [row('1', 0), row('2', 1)], resources: [resA, resB], scopes: [scope], status: status(1900, 2000, false) };
    // The second part lists the resources in another order.
    const p2: RowsAnswer = { rows: [row('3', 0), row('4', 1)], resources: [resB, resA], scopes: [scope], status: status(1000, 1900, true) };
    await last().answer(p1);
    await last().answer(p2);
    const d = runner.getSnapshot().data!;
    expect(d.rows.map((r) => [r.id, d.resources[r.resource]![0]![1]])).toEqual([['1', 'a'], ['2', 'b'], ['3', 'b'], ['4', 'a']]);
    expect(d.resources).toHaveLength(2);
    expect(d.scopes).toHaveLength(1);
  });

  it('continues with the same request plus the answer\'s next, the anchor kept, nothing else changed', async () => {
    const { runner, calls, last } = setup(rowsSpec);
    const request = { op: 'rows' as const, query: QUERY, limit: 2, direction: 'forward' as const, anchor: { time: '1500000000000', inclusive: true }, max_bytes: 4096 };
    runner.ask(request, { target: 10 });
    const next = { v: 1, op: 'rows', query: 'fp', at: 'x', after: 1600, before: 2000, files: 40 };
    await last().answer({ rows: [], resources: [], scopes: [], status: { complete: false, covered: { after: 1500, before: 1600 }, next, settled_before: 0 } });
    expect(calls[1]!.request).toEqual({ ...request, next });
  });

  it('hands rows over and forgets them; the page still counts them', async () => {
    const { runner, calls, last } = setup(rowsSpec);
    const rows = (ids: string[]) => ids.map((id) => ({ id, t: '1', t_source: 'record' as const, resource: 0, scope: 0, level: null, fields: [] }));
    const res = [['service.name', 'a']] as [string, string][];
    const scope = { name: 's', version: '', attributes: [] };
    runner.ask({ op: 'rows', query: QUERY, limit: 4, direction: 'backward' });
    await last().answer({ rows: rows(['1', '2']), resources: [res], scopes: [scope], status: status(1900, 2000, false) });
    const first = runner.take(forgetRows)!;
    expect(first.data.rows.map((r) => r.id)).toEqual(['1', '2']);
    expect(runner.getSnapshot().data!.rows).toEqual([]);
    expect(runner.getSnapshot().data!.resources).toHaveLength(1);
    await last().answer({ rows: rows(['3', '4']), resources: [res], scopes: [scope], status: status(1800, 1900, false) });
    // Four rows in all: the page is full, so no third call.
    expect(calls).toHaveLength(2);
    expect(runner.take(forgetRows)!.data.rows.map((r) => r.id)).toEqual(['3', '4']);
    runner.more(2);
    expect(calls).toHaveLength(3);
  });

  it('continues by echoing next, and merges issues and searched', async () => {
    const { runner, calls, last } = setup(statsSpec);
    runner.ask(statsRequest());
    await last().answer(statsPart(1800, 2000, false, { searched: ['text'], issues: [{ kind: 'source_failed', files: 1 }] }));
    expect(calls[1]!.request.next).toEqual({ v: 1, edge: 1800 });
    await last().answer(statsPart(1000, 1800, true, { searched: ['text', 'k'], issues: [{ kind: 'source_failed', files: 2 }] }));
    const s = runner.getSnapshot();
    expect(s.searched).toEqual(['text', 'k']);
    expect(s.issues).toEqual([{ kind: 'source_failed', files: 3 }]);
    expect(s.state).toEqual({ kind: 'incomplete', issues: [{ kind: 'source_failed', files: 3 }] });
  });

  it('stops a rows question when the page is full, and loads more on demand', async () => {
    const { runner, calls, last } = setup(rowsSpec);
    const rows = (ids: string[]) => ids.map((id) => ({ id, t: '1', t_source: 'record' as const, resource: 0, scope: 0, level: null, fields: [] }));
    const part = (ids: string[], complete: boolean): RowsAnswer => ({
      rows: rows(ids),
      resources: [[]],
      scopes: [{ name: '', version: '', attributes: [] }],
      status: status(1000, 2000, complete),
    });
    runner.ask({ op: 'rows', query: QUERY, limit: 2, direction: 'backward' });
    await last().answer(part(['1', '2'], false));
    expect(runner.getSnapshot().state).toEqual({ kind: 'complete' });
    expect(runner.getSnapshot().hasMore).toBe(true);
    expect(calls).toHaveLength(1);
    runner.more();
    expect(calls).toHaveLength(2);
    await last().answer(part(['3', '4'], true));
    expect(runner.getSnapshot().data!.rows.map((r) => r.id)).toEqual(['1', '2', '3', '4']);
    expect(runner.getSnapshot().hasMore).toBe(false);
  });
});

describe('late answers', () => {
  it('drops the answer to an older question', async () => {
    const { runner, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    runner.ask(statsRequest({ where: [{ key: 'k', op: 'in', values: ['a'] }] }));
    expect(calls[0]!.signal.aborted).toBe(true);
    await calls[0]!.answer(statsPart(1000, 2000, true));
    let s = runner.getSnapshot();
    expect(s.data).toBeNull();
    expect(s.state).toEqual({ kind: 'loading' });
    expect(s.dropped).toBe(1);
    await calls[1]!.answer(statsPart(1000, 2000, true));
    s = runner.getSnapshot();
    expect(s.key).toBe(questionKey('stats', statsRequest({ where: [{ key: 'k', op: 'in', values: ['a'] }] })));
    expect(s.state).toEqual({ kind: 'complete' });
  });

  it('drops a continuation that is no longer expected (after stop)', async () => {
    const { runner, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    await calls[0]!.answer(statsPart(1800, 2000, false));
    runner.stop();
    expect(calls[1]!.signal.aborted).toBe(true);
    await calls[1]!.answer(statsPart(1000, 1800, true));
    const s = runner.getSnapshot();
    expect(s.state).toEqual({ kind: 'counting', waiting: 'stopped' });
    expect(s.parts).toBe(1);
    expect(s.dropped).toBe(1);
    runner.continue();
    expect(calls[2]!.request.next).toEqual({ v: 1, edge: 1800 });
  });

  it('never shows an older question after a failure of the new one', async () => {
    const { runner, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    await calls[0]!.answer(statsPart(1000, 2000, true));
    runner.ask(statsRequest({ before: 1999 }));
    expect(runner.getSnapshot().data).toBeNull();
    await calls[1]!.fail(new ApiError({ kind: 'rejected', error: { code: 'x', message: 'bad', at: '/query/where/0' } }));
    const s = runner.getSnapshot();
    expect(s.state.kind).toBe('failed');
    expect(s.data).toBeNull();
  });
});

describe('the 20-second rule', () => {
  it('continues by itself until 20 s of server time, then waits for continue', async () => {
    const { runner, calls, last } = setup(statsSpec);
    runner.ask(statsRequest());
    // Each call works 6 s: after four calls (24 s) the question waits.
    for (let i = 0; i < 4; i++) await last().answer(statsPart(2000 - (i + 1) * 100, 2000 - i * 100, false), 6000);
    expect(calls).toHaveLength(4);
    expect(runner.getSnapshot().state).toEqual({ kind: 'counting', waiting: 'budget' });
    expect(runner.getSnapshot().usedMs).toBe(24_000);
    expect(runner.getSnapshot().estimateMs).not.toBeNull();
    runner.continue();
    expect(calls).toHaveLength(5);
    // Continue grants another 20 s.
    for (let i = 4; i < 7; i++) await last().answer(statsPart(2000 - (i + 1) * 100, 2000 - i * 100, false), 6000);
    expect(calls).toHaveLength(8);
    await last().answer(statsPart(2000 - 8 * 100, 2000 - 7 * 100, false), 6000);
    expect(runner.getSnapshot().state).toEqual({ kind: 'counting', waiting: 'budget' });
  });

  it('goes on by itself once at the mark when under five seconds are left, then waits as at the mark', async () => {
    const { runner, calls, last } = setup(statsSpec);
    runner.ask(statsRequest());
    // Each call covers 100 s of the 1,000 in 3 s: at 21 s, 300 s are left, about 9 s: it waits.
    for (let i = 0; i < 7; i++) await last().answer(statsPart(2000 - (i + 1) * 100, 2000 - i * 100, false), 3000);
    expect([calls.length, runner.getSnapshot().state]).toEqual([7, { kind: 'counting', waiting: 'budget' }]);

    const b = setup(statsSpec);
    b.runner.ask(statsRequest());
    // 220 s of the window per 5 s: after 4 calls (20 s) 880 s are covered, 120 s (under 3 s) left.
    for (let i = 0; i < 4; i++) await b.last().answer(statsPart(2000 - (i + 1) * 220, 2000 - i * 220, false), 5000);
    expect(b.calls).toHaveLength(5);
    expect(b.runner.getSnapshot().state).toEqual({ kind: 'counting', waiting: null });
    // Still not done after the grace's 5 s: it waits, and does not go on by itself again.
    await b.last().answer(statsPart(1100, 1120, false), 6000);
    expect([b.calls.length, b.runner.getSnapshot().state]).toEqual([5, { kind: 'counting', waiting: 'budget' }]);
  });

  it('counts the server\'s took_ms when the answer has it', async () => {
    const { runner, calls, last } = setup(statsSpec);
    runner.ask(statsRequest());
    // The page waited 30 s, the server says it worked 5 s: four such calls stay under 20 s.
    for (let i = 0; i < 4; i++) await last().answer(statsPart(2000 - (i + 1) * 100, 2000 - i * 100, false, { took_ms: 4000 }), 30_000);
    expect(runner.getSnapshot().usedMs).toBe(16_000);
    expect(calls).toHaveLength(5);
    await last().answer(statsPart(1500, 1600, false, { took_ms: 4000 }), 0);
    expect(runner.getSnapshot().state).toEqual({ kind: 'counting', waiting: 'budget' });
  });

  it('estimates the time left from the first answer', async () => {
    const { runner, last } = setup(statsSpec);
    runner.ask(statsRequest());
    // A tenth of the window in 2 s: about 18 s left.
    await last().answer(statsPart(1900, 2000, false), 2000);
    expect(runner.getSnapshot().estimateMs).toBe(18_000);
  });

  it('estimates a walk from an anchor in the middle over its side of the window only', async () => {
    const rowsPart = (after: number, before: number): RowsAnswer => ({ rows: [], resources: [], scopes: [], status: status(after, before, false) });
    // Backward from 1499: the walk covers [1000, 1500); a tenth of it in 2 s leaves about 18 s.
    const back = setup(rowsSpec);
    back.runner.ask({ op: 'rows', query: QUERY, limit: 10, direction: 'backward', anchor: { time: '1499000000000' } });
    await back.last().answer(rowsPart(1450, 1500), 2000);
    expect(back.runner.getSnapshot().estimateMs).toBe(18_000);
    // Forward from the same instant: [1499, 2000).
    const fwd = setup(rowsSpec);
    fwd.runner.ask({ op: 'rows', query: QUERY, limit: 10, direction: 'forward', anchor: { id: '1499000000000:s:0' } });
    await fwd.last().answer(rowsPart(1499, 1549.1), 2000);
    expect(fwd.runner.getSnapshot().estimateMs).toBeCloseTo(18_000, -2);
  });
});

describe('busy and failures', () => {
  it('retries busy answers with a growing, spread delay and shows the state', async () => {
    const delays: number[] = [];
    for (const r of [0, 0.99]) {
      const { runner, clock, calls } = setup(statsSpec, { random: () => r });
      runner.ask(statsRequest());
      await calls[0]!.answer(busy(400));
      const s = runner.getSnapshot().state;
      expect(s.kind).toBe('busy');
      if (s.kind !== 'busy') return;
      expect(s.attempt).toBe(1);
      delays.push(s.retryAt - clock.t);
      clock.advance(s.retryAt - clock.t);
      expect(calls).toHaveLength(2);
      await calls[1]!.answer(busy(400));
      const s2 = runner.getSnapshot().state;
      if (s2.kind !== 'busy') throw new Error('expected busy');
      expect(s2.attempt).toBe(2);
      expect(s2.retryAt - clock.t).toBeGreaterThan(delays[delays.length - 1]!);
      clock.advance(s2.retryAt - clock.t);
      await calls[2]!.answer(statsPart(1000, 2000, true));
      expect(runner.getSnapshot().state).toEqual({ kind: 'complete' });
    }
    expect(delays[0]).not.toBe(delays[1]);
  });

  it('retries transient failures by itself and not a refusal', async () => {
    const { runner, clock, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    await calls[0]!.fail(new ApiError({ kind: 'unreachable', message: 'down' }));
    let s = runner.getSnapshot().state;
    expect(s.kind === 'failed' && s.retryAt !== null).toBe(true);
    clock.advance(1000);
    expect(calls).toHaveLength(2);
    await calls[1]!.fail(new ApiError({ kind: 'rejected', error: { code: 'invalid', message: 'no', at: '/query' } }));
    s = runner.getSnapshot().state;
    expect(s).toMatchObject({ kind: 'failed', retryAt: null, message: 'no (at /query)' });
    expect(clock.pending()).toBe(0);
    runner.retry();
    expect(calls).toHaveLength(3);
  });

  it('stops retrying a transient failure after five attempts; retry starts a new series', async () => {
    const { runner, clock, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    for (let i = 0; i < 5; i++) {
      await calls[i]!.fail(new ApiError({ kind: 'http', status: 500, message: 'boom' }));
      const s = runner.getSnapshot().state;
      if (s.kind !== 'failed') throw new Error('expected failed');
      if (i < 4) {
        expect(s.retryAt).not.toBeNull();
        clock.advance(s.retryAt! - clock.t);
      } else expect(s.retryAt).toBeNull();
    }
    expect(calls).toHaveLength(5);
    expect(clock.pending()).toBe(0);
    runner.retry();
    expect(calls).toHaveLength(6);
    await calls[5]!.fail(new ApiError({ kind: 'timeout' }));
    expect(runner.getSnapshot().state).toMatchObject({ kind: 'failed', retryAt: expect.any(Number) });
  });

  it('aborts the request in flight on a new question and on clear', () => {
    const { runner, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    runner.clear();
    expect(calls[0]!.signal.aborted).toBe(true);
    expect(runner.getSnapshot().state).toEqual({ kind: 'idle' });
  });

  it('asks nothing when the same question is asked again', () => {
    const { runner, calls } = setup(statsSpec);
    runner.ask(statsRequest());
    runner.ask({ ...statsRequest() });
    expect(calls).toHaveLength(1);
  });
});

describe('the cache of settled parts', () => {
  it('keeps only parts wholly before settled_before, and asks only for the rest', async () => {
    const cache = new SettledCache();
    const first = setup(statsSpec, { cache });
    first.runner.ask(statsRequest());
    // [1600, 2000) is not settled (settled_before is 1500); [1400, 1600) straddles it; the rest is settled.
    await first.last().answer(statsPart(1600, 2000, false));
    await first.last().answer(statsPart(1400, 1600, false));
    await first.last().answer(statsPart(1200, 1400, false));
    await first.last().answer(statsPart(1000, 1200, true));
    const whole = first.runner.getSnapshot().data;
    expect(cache.get(questionKey('stats', statsRequest()))?.hull).toEqual({ after: 1000, before: 1400 });

    const again = setup(statsSpec, { cache });
    again.runner.ask(statsRequest());
    const s = again.runner.getSnapshot();
    expect(s.cachedParts).toBe(2);
    expect(s.covered).toEqual({ after: 1000, before: 1400 });
    // Only the unsettled head is asked, as a narrower window of the same question.
    expect(again.calls).toHaveLength(1);
    expect((again.calls[0]!.request.query as Query).after).toBe(1400);
    expect((again.calls[0]!.request.query as Query).before).toBe(2000);
    await again.last().answer(statsPart(1600, 2000, false));
    await again.last().answer(statsPart(1400, 1600, true));
    expect(again.runner.getSnapshot().state).toEqual({ kind: 'complete' });
    expect(again.runner.getSnapshot().data).toEqual(whole);
  });

  it('adds a bucket split between a cached part and the head asked over a narrower window', async () => {
    const cache = new SettledCache();
    const timeline = (buckets: { start: number; end: number; count: number }[]) => ({ step: 100, origin: 0, by: 'level', buckets });
    // Not settled (it ends after 1500): asked again later as the head [1420, 1600).
    const head: StatsAnswer = {
      timeline: timeline([{ start: 1420, end: 1500, count: 80 }, { start: 1500, end: 1600, count: 100 }]),
      status: status(1420, 1600, false),
    };
    const first = setup(statsSpec, { cache });
    first.runner.ask(statsRequest({ before: 1600 }));
    await first.last().answer({ ...head, timeline: timeline([{ start: 1400, end: 1500, count: 80 }, { start: 1500, end: 1600, count: 100 }]) });
    // Settled, and shares the bucket at 1400 with the part above.
    await first.last().answer({ timeline: timeline([{ start: 1350, end: 1400, count: 50 }, { start: 1400, end: 1420, count: 20 }]), status: status(1350, 1420, true) });

    const again = setup(statsSpec, { cache });
    again.runner.ask(statsRequest({ before: 1600 }));
    expect((again.calls[0]!.request.query as Query).after).toBe(1420);
    await again.last().answer({ ...head, status: status(1420, 1600, true) });
    // A merged bucket spans its slot within the window, wherever its pieces were clipped.
    expect(again.runner.getSnapshot().data!.timeline!.buckets).toEqual([
      { start: 1300, end: 1400, count: 50 },
      { start: 1400, end: 1500, count: 100 },
      { start: 1500, end: 1600, count: 100 },
    ]);
  });

  it('goes on after the cached run with its continuation', async () => {
    const cache = new SettledCache();
    const first = setup(statsSpec, { cache });
    first.runner.ask(statsRequest());
    await first.last().answer(statsPart(1400, 2000, false));
    await first.last().answer(statsPart(1200, 1400, false));
    first.runner.stop();

    const again = setup(statsSpec, { cache });
    again.runner.ask(statsRequest());
    await again.last().answer(statsPart(1400, 2000, true));
    // The head is done; the rest continues from the cached part's next.
    expect(again.calls[1]!.request.next).toEqual({ v: 1, edge: 1200 });
    expect((again.calls[1]!.request.query as Query).after).toBe(1000);
  });

  it('keeps nothing of a question that never settles', async () => {
    const cache = new SettledCache();
    const { runner, last } = setup(statsSpec, { cache });
    runner.ask(statsRequest({ after: 1600 }));
    await last().answer(statsPart(1600, 2000, true));
    expect(cache.size).toBe(0);
  });
});

describe('single calls', () => {
  /** A transport answering from a list, one entry per call; a function entry throws. */
  function scriptedOnce(script: (unknown | (() => never))[]) {
    let n = 0;
    const transport = (async () => {
      const next = script[n++];
      if (typeof next === 'function') (next as () => never)();
      return next;
    }) as unknown as Transport;
    return { transport, calls: () => n };
  }
  /** A clock whose timers fire at once, recording the waits. */
  const waits: number[] = [];
  const instant: Clock = {
    now: () => 0,
    setTimeout: (fn, ms) => {
      waits.push(ms);
      queueMicrotask(fn);
      return 0;
    },
    clearTimeout: () => {},
  };
  const record = { gone: true };
  const fail = (kind: 'timeout' | 'rejected') => () => {
    throw new ApiError(kind === 'timeout' ? { kind } : { kind, error: { code: 'invalid_id', message: 'no', at: '/id' } });
  };

  it('waits out busy answers with the runner\'s delay, then answers', async () => {
    waits.length = 0;
    const { transport, calls } = scriptedOnce([busy(300), busy(300), record]);
    const states: string[] = [];
    const a = await singleCall(transport, 'record', { op: 'record', id: 'x' }, { clock: instant, random: () => 0.5, onState: (s) => states.push(`${s.kind}${s.attempt}`) });
    expect(a).toEqual(record);
    expect(calls()).toBe(3);
    expect(states).toEqual(['busy1', 'busy2']);
    expect(waits).toEqual([busyDelay(300, 1, () => 0.5), busyDelay(300, 2, () => 0.5)]);
  });

  it('retries transient failures up to the cap, and not a refusal', async () => {
    waits.length = 0;
    const many = scriptedOnce(Array.from({ length: 10 }, () => fail('timeout')));
    await expect(singleCall(many.transport, 'record', { op: 'record', id: 'x' }, { clock: instant, random: () => 0.5 })).rejects.toMatchObject({ detail: { kind: 'timeout' } });
    expect(many.calls()).toBe(MAX_ATTEMPTS);
    expect(waits).toEqual([1, 2, 3, 4].map((n) => retryDelay(n, () => 0.5)));
    const refused = scriptedOnce([fail('rejected'), record]);
    await expect(singleCall(refused.transport, 'record', { op: 'record', id: 'x' }, { clock: instant })).rejects.toMatchObject({ detail: { kind: 'rejected' } });
    expect(refused.calls()).toBe(1);
  });

  it('stops when aborted', async () => {
    const ctrl = new AbortController();
    ctrl.abort();
    const { transport } = scriptedOnce([record]);
    await expect(singleCall(transport, 'record', { op: 'record', id: 'x' }, { signal: ctrl.signal })).rejects.toMatchObject({ detail: { kind: 'aborted' } });
  });
});

describe('mergeIssues and a file whose rows could not be read (R10)', () => {
  it('counts a file named by several pages once, and still adds the files of a walk', () => {
    const rowsFailed = (file: string, files = 1) => ({ kind: 'source_failed' as const, files, detail: `${file}: cannot read its rows: corrupt index` });
    const walk = { kind: 'source_failed' as const, files: 2, detail: 'corrupt index' };
    let issues = mergeIssues([], [rowsFailed('a.sfst')]);
    issues = mergeIssues(issues, [rowsFailed('a.sfst')]);
    issues = mergeIssues(issues, [rowsFailed('a.sfst')]);
    expect(issues.map((i) => ('files' in i ? i.files : null))).toEqual([1]);
    issues = mergeIssues(issues, [walk]);
    issues = mergeIssues(issues, [rowsFailed('b.sfst', 2)]);
    expect(issues.map((i) => ('files' in i ? i.files : null))).toEqual([5]);
    // The two feeders of the list each name the file: once in all.
    expect(mergeIssues([rowsFailed('a.sfst')], [rowsFailed('a.sfst')]).map((i) => ('files' in i ? i.files : null))).toEqual([1]);
  });
});

describe('the budget issue of a rows page', () => {
  it('is the normal walk, not kept among the issues (seen on q90)', () => {
    expect(rowsSpec.quiet?.({ kind: 'budget', detail: 'the walk stopped at its budget' })).toBe(true);
    expect(rowsSpec.quiet?.({ kind: 'source_failed', files: 1, detail: 'x' })).toBe(false);
  });
});
