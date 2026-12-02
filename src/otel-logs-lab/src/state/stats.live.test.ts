import { describe, expect, it } from 'vitest';
import { ApiError, pageShape, type Transport } from '../api/client';
import type { Clock } from '../api/parts';
import { validateAnswer } from '../api/validate';
import type { StatsAnswer, StatsRequest, TimelineAnswer } from '../api/wire';
import { handle, truth, type FakeContext } from '../fake/plugin';
import { StatsCoordinator, sectionKey, type SectionView } from './stats';

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

class ManualClock implements Clock {
  t = 1000;
  now = () => this.t;
  setTimeout = () => 0;
  clearTimeout = () => {};
}

interface Call {
  request: StatsRequest;
  signal: AbortSignal;
  answer(a: StatsAnswer): Promise<void>;
}

function scripted() {
  const calls: Call[] = [];
  const transport = ((_op: string, request: StatsRequest, signal: AbortSignal) =>
    new Promise((resolve) => {
      calls.push({ request, signal, answer: async (a) => (resolve(a), await settle()) });
    })) as unknown as Transport;
  const c = new StatsCoordinator({ transport, clock: new ManualClock(), publishOutcome: false, pageNow: () => 42 });
  return { c, calls };
}

const TL = { timeline: { step: 100, origin: 0 } };
const KEY = sectionKey(TL);
const done = (complete = true) => ({ complete, covered: { after: 0, before: 0 }, settled_before: 0 });
const tl = (buckets: [number, number][]): TimelineAnswer => ({ step: 100, origin: 0, buckets: buckets.map(([start, count]) => ({ start, end: start + 100, count })) });
const counts = (v: SectionView<TimelineAnswer>) => v.data!.buckets.map((b) => [b.start, b.count]);

describe('refreshing the head of a timeline (live)', () => {
  it('replaces the buckets it overlaps, drops those that left the range, and says the range of the total', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    c.register(TL);
    c.register({ values: 'attributes.a' });
    await settle();
    await calls[0]!.answer({ status: done(), timeline: tl([[1000, 1], [1100, 2], [1200, 3], [1300, 4], [1400, 5]]) });
    // The head from 1350 (moved down to 1300) to 1700, over a 500 s range: buckets ending by 1200 go.
    c.refreshHead(1350, 1700, 500);
    const head = calls[1]!;
    expect(head.request).toEqual({ op: 'stats', query: { after: 1300, before: 1700, where: [] }, timeline: { step: 100, origin: 0 } });
    expect(c.view<TimelineAnswer>(KEY).head!.state.kind).toBe('loading');
    await head.answer({ status: done(), timeline: tl([[1300, 9], [1400, 8], [1500, 7], [1600, 6]]) });
    const v = c.view<TimelineAnswer>(KEY);
    expect(counts(v)).toEqual([[1200, 3], [1300, 9], [1400, 8], [1500, 7], [1600, 6]]);
    expect(v.window).toEqual({ after: 1200, before: 1700 });
    expect(v.head).toEqual({ at: 42, state: { kind: 'complete' } });
    // Values are not asked again.
    expect(calls).toHaveLength(2);
  });

  it('keeps the old buckets while a head request is busy, and skips a newer refresh rather than abort it', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    c.register(TL);
    await settle();
    await calls[0]!.answer({ status: done(), timeline: tl([[1300, 4], [1400, 5]]) });
    const first = c.refreshHead(1400, 1600, 500);
    expect(first.skipped).toBe(false);
    const second = c.refreshHead(1450, 1650, 500);
    expect(second.skipped).toBe(true);
    expect(calls).toHaveLength(2);
    expect(calls[1]!.signal.aborted).toBe(false);
    let settledWith: { usedMs: number; matched: unknown } | null = null;
    void second.settled.then((x) => (settledWith = x));
    await calls[1]!.answer({ status: { busy: true, retry_after_ms: 1000 } } as never);
    expect(counts(c.view<TimelineAnswer>(KEY))).toEqual([[1300, 4], [1400, 5]]);
    expect(c.view<TimelineAnswer>(KEY).head!.state.kind).toBe('busy');
    // Busy is still in flight: the runner asks again by itself.
    expect(settledWith).toBeNull();
    expect(c.refreshHead(1450, 1650, 500).skipped).toBe(true);
  });

  it('says when the head requests in flight settle, with their longest server time; the next is then asked', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    c.register(TL);
    c.register({ timeline: TL.timeline, also: [{ key: 'level', op: 'gte', value: 'error' }] });
    await settle();
    await calls[0]!.answer({ status: done(), timeline: tl([[1400, 5]]) });
    await calls[1]!.answer({ status: done(), timeline: tl([[1400, 1]]) });
    const r = c.refreshHead(1400, 1600, 500);
    let settledWith: { usedMs: number; matched: unknown } | null = null;
    void r.settled.then((x) => (settledWith = x));
    expect(calls).toHaveLength(4);
    await calls[2]!.answer({ status: { ...done(), took_ms: 30 }, timeline: tl([[1500, 2]]) });
    expect(settledWith).toBeNull();
    expect(c.refreshHead(1500, 1700, 500).skipped).toBe(true);
    await calls[3]!.answer({ status: { ...done(), took_ms: 70 }, timeline: tl([[1500, 1]]) });
    // With the count of the page's own question over the head (live's rate), not the errors column's.
    const own = calls[2]!.request.query.where.length === 0 ? 2 : 1;
    expect(settledWith).toEqual({ usedMs: 70, matched: { records: own, from: 1400, to: 1600 } });
    expect(c.refreshHead(1500, 1700, 500).skipped).toBe(false);
    expect(calls).toHaveLength(6);
  });

  it('drops a head request in flight when the question changes, and that settles it', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    c.register(TL);
    await settle();
    await calls[0]!.answer({ status: done(), timeline: tl([[1400, 5]]) });
    const r = c.refreshHead(1400, 1600, 500);
    c.setQuery({ after: 1000, before: 1500, where: [{ key: 'level', op: 'in', values: ['error'] }] });
    expect(calls[1]!.signal.aborted).toBe(true);
    expect(c.view<TimelineAnswer>(KEY).head).toBeNull();
    await expect(r.settled).resolves.toEqual({ usedMs: 0, matched: null });
  });
});

describe('a head refresh against the fake plugin, whose clock moves', () => {
  const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
  const NOW_S = Math.floor(NOW / 1000);

  function fakeTransport(ctx: FakeContext): Transport {
    return async (op, request) => {
      const r = handle(request, ctx);
      if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
      const body = JSON.parse(r.body);
      expect(validateAnswer(op, body)).toEqual([]);
      return pageShape(op, body) as never;
    };
  }

  function until(c: StatsCoordinator, ok: () => boolean): Promise<void> {
    return new Promise((resolve) => {
      if (ok()) return resolve();
      const off = c.subscribe(() => {
        if (ok()) {
          off();
          resolve();
        }
      });
    });
  }

  it('after a refresh, the head equals the truth, late records included', async () => {
    const ctx: FakeContext = { scenario: 'default', seed: 7, nowMs: NOW };
    const c = new StatsCoordinator({ transport: fakeTransport(ctx), publishOutcome: false, pageNow: () => ctx.nowMs });
    const range = 3600;
    const timeline = { step: 60, origin: 0 };
    c.setQuery({ after: NOW_S + 1 - range, before: NOW_S + 1, where: [] });
    c.register({ timeline });
    const key = sectionKey({ timeline });
    const finished = () => ['complete', 'incomplete'].includes(c.view(key).state.kind);
    await until(c, finished);

    // Two minutes later: new records, and late ones landing in minutes already counted.
    ctx.nowMs = NOW + 120_000;
    const to = NOW_S + 121;
    const before = c.view<TimelineAnswer>(key).data!.buckets.map((b) => ({ ...b }));
    c.refreshHead(NOW_S - 600, to, range);
    await until(c, () => c.view(key).head?.at === ctx.nowMs);

    const after = to - range;
    const want = truth(ctx, { op: 'stats', query: { after, before: to, where: [] }, timeline } as never).timeline!.buckets;
    const got = c.view<TimelineAnswer>(key).data!.buckets;
    const from = Math.floor((NOW_S - 600) / 60) * 60;
    expect(got.filter((b) => b.start >= from)).toEqual(want.filter((b) => b.start >= from));
    // Late records exist here: the same old window counts more two minutes later. The head, equal to the
    // truth above, includes them.
    const sum = (nowMs: number) =>
      truth({ ...ctx, nowMs }, { op: 'stats', query: { after: from, before: NOW_S + 1, where: [] }, timeline } as never).timeline!.buckets.reduce((n, b) => n + b.count, 0);
    expect(sum(NOW + 120_000)).toBeGreaterThan(sum(NOW));
    expect(before.length).toBeGreaterThan(0);
    // Buckets that left the range are gone whole.
    expect(got.every((b) => b.end > after)).toBe(true);
    expect(c.view<TimelineAnswer>(key).window!.before).toBe(to);
    c.dispose();
  });
});

describe('the question total', () => {
  it('rides on a registered timeline, else asks a timeline of few buckets, and never shows in sharedWith', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [] });
    const off = c.registerKey(JSON.stringify(['T']));
    c.register({ values: 'attributes.a' });
    await settle();
    expect(calls).toHaveLength(1);
    expect(calls[0]!.request.timeline).toEqual({ step: 100, origin: 0 });
    expect(c.view(sectionKey({ values: 'attributes.a' })).sharedWith).toEqual([sectionKey({ values: 'attributes.a' })]);
    await calls[0]!.answer({
      status: done(),
      timeline: tl([[0, 2], [100, 3]]),
      values: [{ key: 'attributes.a', countable: true, matches: 5, null: 0, values: [], truncated: false }],
    });
    expect(c.total()).toMatchObject({ total: 5, done: true });
    off();
  });

  it('adds nothing while the chart has a timeline', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [] });
    c.register(TL);
    c.registerKey(JSON.stringify(['T']));
    await settle();
    expect(calls).toHaveLength(1);
    await calls[0]!.answer({ status: done(false), timeline: tl([[4700, 7]]) });
    expect(c.total()).toMatchObject({ total: 7, done: false });
    expect(c.view(KEY).sharedWith).toEqual([KEY]);
  });
});

describe('sections with extra conditions', () => {
  it('travel in their own request with the conditions added', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [{ key: 'level', op: 'in', values: ['error'] }] });
    c.register(TL);
    const svc = { key: 'resource.attributes.service.name', op: 'in' as const, values: ['api'] };
    c.register({ timeline: { step: 100, origin: 0, by: 'level' }, also: [svc] });
    await settle();
    const wheres = calls.map((x) => x.request.query.where);
    expect(wheres).toHaveLength(2);
    expect(wheres).toContainEqual([{ key: 'level', op: 'in', values: ['error'] }]);
    expect(wheres).toContainEqual([{ key: 'level', op: 'in', values: ['error'] }, svc]);
  });
});

describe('round 6', () => {
  it('the total is one object while nothing changes, and carries the issues', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [] });
    c.registerKey(JSON.stringify(['T']));
    expect(c.total()).toBe(c.total());
    await settle();
    expect(c.total()).toBe(c.total());
    await calls[0]!.answer({ status: { ...done(), issues: [{ kind: 'source_failed', files: 2 }] }, timeline: tl([[0, 4]]) });
    const t = c.total();
    expect(t).toBe(c.total());
    expect(t).toMatchObject({ total: 4, done: true, issues: [{ kind: 'source_failed', files: 2 }] });
  });

  it('publishes its own failures to the outcomes', async () => {
    const { outcomeStore } = await import('./outcome');
    const { ApiError } = await import('../api/client');
    const transport = (async () => {
      throw new ApiError({ kind: 'http', status: 400, message: 'no' });
    }) as unknown as Transport;
    const c = new StatsCoordinator({ transport, clock: new ManualClock() });
    c.setQuery({ after: 0, before: 4800, where: [] });
    c.register(TL);
    await settle();
    await settle();
    const o = outcomeStore.entries().find(([s]) => s === 'stats')![1];
    expect(o.failure).toMatchObject({ transient: false });
    c.dispose();
  });
});

describe('counting one values section again over the slid window', () => {
  const VA = sectionKey({ values: 'attributes.a' });
  const VB = sectionKey({ values: 'attributes.b' });
  const vals = (key: string, n: number) => ({ key, countable: true as const, matches: n, null: 0, values: [['x', n]] as [string, number][], truncated: false });

  it('asks that key alone over the window live slid to; the others and the question stay; then the view says the new window', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [{ key: 'level', op: 'in', values: ['error'] }] });
    c.register(TL);
    c.register({ values: 'attributes.a' });
    c.register({ values: 'attributes.b' });
    await settle();
    await calls[0]!.answer({ status: { ...done(), covered: { after: 1000, before: 1500 } }, timeline: tl([[1400, 5]]), values: [vals('attributes.a', 5), vals('attributes.b', 4)] });
    c.refreshHead(1400, 1700, 500);
    await calls[1]!.answer({ status: done(), timeline: tl([[1400, 6], [1600, 2]]) });
    const timelineBefore = c.view<TimelineAnswer>(KEY);
    const bBefore = c.view(VB);

    c.refreshValues('attributes.a');
    const r = calls[2]!;
    expect(r.request).toEqual({ op: 'stats', query: { after: 1200, before: 1700, where: [{ key: 'level', op: 'in', values: ['error'] }] }, values: [{ key: 'attributes.a' }] });
    // Until the new count completes, the earlier counts stay, and the view says a count is running.
    const running = c.view(VA);
    expect(running.data).toMatchObject({ matches: 5 });
    expect(running.window).toEqual({ after: 1000, before: 1500 });
    expect(running.refresh).toEqual({ window: { after: 1200, before: 1700 }, at: null, state: { kind: 'loading' } });
    expect(c.view(VA)).toBe(running);

    await r.answer({ status: { ...done(), covered: { after: 1200, before: 1700 } }, values: [vals('attributes.a', 9)] });
    const v = c.view(VA);
    expect(v.data).toMatchObject({ matches: 9 });
    expect(v.window).toEqual({ after: 1200, before: 1700 });
    expect(v.covered).toEqual({ after: 1200, before: 1700 });
    expect(v.refresh).toEqual({ window: { after: 1200, before: 1700 }, at: 42, state: { kind: 'complete' } });
    expect(c.view(VA)).toBe(v);
    // Nobody else moved: the timeline and the other field are the same objects, and nothing else was asked.
    expect(c.view(KEY)).toBe(timelineBefore);
    expect(c.view(VB)).toBe(bBefore);
    expect(calls).toHaveLength(3);
  });

  it('without a slid window it counts the question’s window; an explicit window wins', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    c.register({ values: 'attributes.a' });
    await settle();
    c.refreshValues(['attributes.a', 'attributes.nope']);
    expect(calls[1]!.request.query).toMatchObject({ after: 1000, before: 1500 });
    expect(calls[1]!.request.values).toEqual([{ key: 'attributes.a' }]);
    c.refreshValues('attributes.a', { after: 1100, before: 1600 });
    expect(calls[1]!.signal.aborted).toBe(true);
    expect(calls[2]!.request.query).toMatchObject({ after: 1100, before: 1600 });
  });

  it('a failed count keeps the earlier counts; retry asks it again; a change of question or a closed field drops it', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [] });
    const off = c.register({ values: 'attributes.a' });
    await settle();
    await calls[0]!.answer({ status: done(), values: [vals('attributes.a', 5)] });
    c.refreshValues('attributes.a');
    await calls[1]!.answer({ status: { busy: true, retry_after_ms: 1000 } } as never);
    expect(c.view(VA).data).toMatchObject({ matches: 5 });
    expect(c.view(VA).refresh!.state.kind).toBe('busy');
    off();
    await settle();
    c.register({ values: 'attributes.a' });
    expect(c.view(VA).refresh).toBeNull();
    c.refreshValues('attributes.a');
    const again = calls.at(-1)!;
    c.setQuery({ after: 1000, before: 1500, where: [{ key: 'level', op: 'in', values: ['warn'] }] });
    expect(again.signal.aborted).toBe(true);
    expect(c.view(VA).refresh).toBeNull();
  });
});
