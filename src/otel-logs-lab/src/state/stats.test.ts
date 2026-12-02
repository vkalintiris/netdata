import { describe, expect, it } from 'vitest';
import type { Transport } from '../api/client';
import { SettledCache, type Clock } from '../api/parts';
import type { Query, StatsAnswer, StatsRequest } from '../api/wire';
import { JOIN_MS, StatsCoordinator, questionKeyOf, sectionKey } from './stats';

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

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

function setup() {
  const clock = new ManualClock();
  const calls: Call[] = [];
  const transport = ((_op: string, request: StatsRequest, signal: AbortSignal) =>
    new Promise((resolve) => {
      calls.push({
        request,
        signal,
        answer: async (a) => {
          resolve(a);
          await settle();
        },
      });
    })) as unknown as Transport;
  const c = new StatsCoordinator({ transport, clock, cache: new SettledCache() });
  return { c, calls, clock, live: () => calls.filter((x) => !x.signal.aborted) };
}

const Q = (before = 2000): Query => ({ after: 1000, before, where: [] });
const TL = { timeline: { step: 100, origin: 0, by: 'level' } };
const A = { values: 'attributes.a' };
const B = { values: 'attributes.b' };

/** An answer with every section the request asked, covering [after, before). */
function answer(req: StatsRequest, after: number, before: number, complete: boolean): StatsAnswer {
  const a: StatsAnswer = {
    status: { complete, covered: { after, before }, settled_before: 0, ...(complete ? {} : { next: { v: 1, edge: after } }) },
  };
  if (req.timeline) a.timeline = { step: 100, origin: 0, buckets: [{ start: after, end: after + 100, count: 1 }] };
  if (req.values) a.values = req.values.map(({ key }) => ({ key, countable: true, matches: 1, null: 0, values: [['x', 1]], truncated: false }));
  return a;
}

const sections = (r: StatsRequest) => [r.timeline ? 'timeline' : null, ...(r.values ?? []).map((v) => v.key)].filter(Boolean);

describe('the stats coordinator', () => {
  it('sends the sections registered together in one request', async () => {
    const { c, calls } = setup();
    c.register(TL);
    c.register(A);
    c.register(B);
    c.setQuery(Q());
    await settle();
    expect(calls).toHaveLength(1);
    expect(sections(calls[0]!.request)).toEqual(['timeline', 'attributes.a', 'attributes.b']);
    await calls[0]!.answer(answer(calls[0]!.request, 1000, 2000, true));
    expect(c.view(TL).state).toEqual({ kind: 'complete' });
    expect(c.view<{ key: string }>(A).data?.key).toBe('attributes.a');
    expect(c.view(B).sharedWith).toEqual(c.view(TL).sharedWith);
  });

  it('lets a section that arrives moments later join the young request', async () => {
    const { c, calls, live, clock } = setup();
    c.register(TL);
    c.setQuery(Q());
    await settle();
    clock.t += JOIN_MS / 2;
    c.register(A);
    await settle();
    expect(calls[0]!.signal.aborted).toBe(true);
    expect(live()).toHaveLength(1);
    expect(sections(live()[0]!.request)).toEqual(['timeline', 'attributes.a']);
  });

  it('asks a section added later with a request of its own carrying only it', async () => {
    const { c, calls, clock } = setup();
    c.register(TL);
    c.register(A);
    c.setQuery(Q());
    await settle();
    await calls[0]!.answer(answer(calls[0]!.request, 1500, 2000, false));
    clock.t += JOIN_MS * 2;
    c.register(B);
    await settle();
    expect(calls).toHaveLength(3);
    // The first request continues; the new one carries only the new field.
    expect(calls[1]!.request.next).toEqual({ v: 1, edge: 1500 });
    expect(sections(calls[2]!.request)).toEqual(['attributes.b']);
    expect(c.requests()).toEqual([[sectionKey(TL), sectionKey(A)], [sectionKey(B)]]);
  });

  it('aborts a request that serves nobody, and keeps one that still serves a section', async () => {
    const { c, calls, clock } = setup();
    const offTl = c.register(TL);
    c.register(A);
    c.setQuery(Q());
    await settle();
    clock.t += JOIN_MS * 2;
    const offB = c.register(B);
    await settle();
    offB();
    await settle();
    expect(calls[1]!.signal.aborted).toBe(true);
    offTl();
    await settle();
    // The values of A are still shown: the shared request goes on.
    expect(calls[0]!.signal.aborted).toBe(false);
    expect(c.requests()).toHaveLength(1);
  });

  it('starts one new shared request when the question changes', async () => {
    const { c, calls } = setup();
    c.register(TL);
    c.register(A);
    c.setQuery(Q());
    await settle();
    c.setQuery(Q(1900));
    await settle();
    expect(calls[0]!.signal.aborted).toBe(true);
    expect(calls).toHaveLength(2);
    expect(calls[1]!.request.query.before).toBe(1900);
    expect(sections(calls[1]!.request)).toEqual(['timeline', 'attributes.a']);
    expect(c.view(TL).question).toBe(questionKeyOf(Q(1900)));
  });

  it('re-asks only the timeline when the grid changes', async () => {
    const { c, calls, clock } = setup();
    const offTl = c.register(TL);
    c.register(A);
    c.setQuery(Q());
    await settle();
    await calls[0]!.answer(answer(calls[0]!.request, 1000, 2000, true));
    clock.t += JOIN_MS * 2;
    offTl();
    c.register({ timeline: { step: 50, origin: 0, by: 'level' } });
    await settle();
    expect(calls).toHaveLength(2);
    expect(sections(calls[1]!.request)).toEqual(['timeline']);
    expect(calls[1]!.request.timeline?.step).toBe(50);
    // The values keep their answer.
    expect(c.view(A).state).toEqual({ kind: 'complete' });
  });

  it('splits more value keys than the plugin takes into further requests', async () => {
    const { c, calls } = setup();
    c.register(TL);
    for (let i = 0; i < 40; i++) c.register({ values: `attributes.k${String(i).padStart(2, '0')}` });
    c.setQuery(Q());
    await settle();
    expect(calls.map((x) => [!!x.request.timeline, x.request.values?.length ?? 0])).toEqual([
      [true, 32],
      [false, 8],
    ]);
  });

  it('gives the counted values of an open key without registering anything', async () => {
    const { c, calls } = setup();
    expect(c.countedValues('attributes.a')).toBeNull();
    const off = c.register(A);
    c.setQuery(Q());
    await settle();
    await calls[0]!.answer(answer(calls[0]!.request, 1000, 2000, true));
    expect(c.countedValues('attributes.a')).toMatchObject({ key: 'attributes.a', values: [['x', 1]] });
    expect(c.countedValues('attributes.b')).toBeNull();
    expect(calls).toHaveLength(1);
    off();
    await settle();
    expect(c.countedValues('attributes.a')).toBeNull();
  });

  it('stops and continues the shared request for every section on it', async () => {
    const { c, calls } = setup();
    c.register(TL);
    c.register(A);
    c.setQuery(Q());
    await settle();
    await calls[0]!.answer(answer(calls[0]!.request, 1500, 2000, false));
    c.view(TL).stop();
    expect(calls[1]!.signal.aborted).toBe(true);
    expect(c.view(A).state).toEqual({ kind: 'counting', waiting: 'stopped' });
    c.view(A).continue();
    expect(calls).toHaveLength(3);
    expect(calls[2]!.request.next).toEqual({ v: 1, edge: 1500 });
    await calls[2]!.answer(answer(calls[2]!.request, 1000, 1500, true));
    expect(c.view(TL).state).toEqual({ kind: 'complete' });
    expect(c.view(TL).data).toMatchObject({ buckets: [{ start: 1000 }, { start: 1500 }] });
  });

  it("gives each section only its own uncounted issues; another section's issue leaves it complete", async () => {
    const { c, calls } = setup();
    const by = { timeline: { step: 100, origin: 0, by: 'attributes.a' } };
    c.register(by);
    c.register(A);
    c.register(B);
    c.registerKey('["T"]');
    c.setQuery(Q());
    await settle();
    const a = answer(calls[0]!.request, 1000, 2000, true);
    const u = (section: 'timeline' | 'values', key: string) => ({ kind: 'uncounted' as const, section, key, records: 3, files: 1 });
    a.status.issues = [u('timeline', 'attributes.a'), u('values', 'attributes.a'), { kind: 'remote_unavailable', files: 2 }];
    await calls[0]!.answer(a);
    expect(c.view(by).issues).toEqual([u('timeline', 'attributes.a'), { kind: 'remote_unavailable', files: 2 }]);
    expect(c.view(A).issues).toEqual([u('values', 'attributes.a'), { kind: 'remote_unavailable', files: 2 }]);
    expect(c.view(B).issues).toEqual([{ kind: 'remote_unavailable', files: 2 }]);
    expect(c.view(B).state).toEqual({ kind: 'incomplete', issues: [{ kind: 'remote_unavailable', files: 2 }] });
    // The breakdown's uncounted records are still counted: the total is exact.
    expect(c.total().issues).toEqual([{ kind: 'remote_unavailable', files: 2 }]);

    a.status.issues = [u('values', 'attributes.a')];
    const { c: c2, calls: calls2 } = setup();
    c2.register(by);
    c2.register(B);
    c2.setQuery(Q());
    await settle();
    await calls2[0]!.answer({ ...answer(calls2[0]!.request, 1000, 2000, true), status: { ...a.status } });
    expect(c2.view(by).state).toEqual({ kind: 'complete' });
    expect(c2.view(B).state).toEqual({ kind: 'complete' });
  });
});
