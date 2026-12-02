// Conditions combined by family (`combineConditions`), placing a condition without replacing another
// silently (`placeCondition`), and the statistics coordinator asking a section's extra conditions combined
// with the page's: through the fake plugin, which refuses two conditions of one family on one key as the
// plugin does, the services view's errors column and expanded service give the truth under a page that
// already filters level or service, live included.

import { describe, expect, it, vi } from 'vitest';
import { ApiError, pageShape, type Transport } from '../api/client';
import type { Clock } from '../api/parts';
import { validateAnswer } from '../api/validate';
import type { Condition, Query, StatsAnswer, StatsRequest, TimelineAnswer, TimelineRequest } from '../api/wire';
import { handle, truth, type FakeContext } from '../fake/plugin';
import { combineConditions, placeCondition, replaceCondition, withOperator, type Combination } from './query';
import { StatsCoordinator, sectionKey } from './stats';

vi.setConfig({ testTimeout: 60_000 });

const K = 'attributes.http.route';
const N = 'attributes.code';
const C = (key: string, op: string, v: string | (string | null)[]) => (Array.isArray(v) ? { key, op, values: v } : { key, op, value: v }) as Condition;
const where = (w: Condition[]): Combination => ({ kind: 'where', where: w });

describe('combining conditions by family', () => {
  const pairs: Record<string, [Condition[], Condition[], Combination]> = {
    'in with in: the values in both': [[C(K, 'in', ['a', 'b', null])], [C(K, 'in', [null, 'b', 'c'])], where([C(K, 'in', ['b', null])])],
    'in with in, nothing in common: nothing matches': [[C(K, 'in', ['a'])], [C(K, 'in', ['b'])], { kind: 'nothing', key: K }],
    'not_in with not_in: the values of either': [[C(K, 'not_in', ['a'])], [C(K, 'not_in', ['b', 'a'])], where([C(K, 'not_in', ['a', 'b'])])],
    'in with not_in: the included values not excluded': [[C(K, 'in', ['a', 'b'])], [C(K, 'not_in', ['a'])], where([C(K, 'in', ['b'])])],
    'not_in with in: the same, an in': [[C(K, 'not_in', [null])], [C(K, 'in', ['a', null])], where([C(K, 'in', ['a'])])],
    'in with not_in of all its values: nothing matches': [[C(K, 'in', ['a'])], [C(K, 'not_in', ['a', 'b'])], { kind: 'nothing', key: K }],
    'gt with gt: the larger': [[C(N, 'gt', '5')], [C(N, 'gt', '10')], where([C(N, 'gt', '10')])],
    'gte with gt at the same value: gt': [[C(N, 'gte', '5')], [C(N, 'gt', '5')], where([C(N, 'gt', '5')])],
    'gt with gte at the same value: gt': [[C(N, 'gt', '5')], [C(N, 'gte', '5')], where([C(N, 'gt', '5')])],
    'gte with gte: the larger, numerically': [[C(N, 'gte', '9')], [C(N, 'gte', '10')], where([C(N, 'gte', '10')])],
    'gte with gt below it: gte': [[C(N, 'gte', '7')], [C(N, 'gt', '6.5')], where([C(N, 'gte', '7')])],
    'lt with lt: the smaller': [[C(N, 'lt', '10')], [C(N, 'lt', '9')], where([C(N, 'lt', '9')])],
    'lte with lt at the same value: lt': [[C(N, 'lte', '3')], [C(N, 'lt', '3')], where([C(N, 'lt', '3')])],
    'lte with lte: the smaller': [[C(N, 'lte', '-1')], [C(N, 'lte', '2')], where([C(N, 'lte', '-1')])],
    'lt with lte below it: lte': [[C(N, 'lt', '3')], [C(N, 'lte', '2')], where([C(N, 'lte', '2')])],
    'level gte with gte: by the order of levels': [[C('level', 'gte', 'warn')], [C('level', 'gte', 'error')], where([C('level', 'gte', 'error')])],
    'level gte error under the page’s gte fatal: fatal stays': [[C('level', 'gte', 'fatal')], [C('level', 'gte', 'error')], where([C('level', 'gte', 'fatal')])],
    'level lte with lt: the lower level wins': [[C('level', 'lte', 'info')], [C('level', 'lt', 'error')], where([C('level', 'lte', 'info')])],
    'level lt with lt: the lower level wins': [[C('level', 'lt', 'error')], [C('level', 'lt', 'warn')], where([C('level', 'lt', 'warn')])],
    'contains with contains: cannot be combined': [
      [C('body', 'contains', 'a')],
      [C('body', 'contains', 'b')],
      { kind: 'clash', key: 'body', family: 'contains', message: 'two `contains` conditions on `body` cannot be combined into one' },
    ],
    'regex with regex: cannot be combined': [
      [C(K, 'regex', 'a.*')],
      [C(K, 'regex', 'b.*')],
      { kind: 'clash', key: K, family: 'regex', message: 'two `regex` conditions on `attributes.http.route` cannot be combined into one' },
    ],
    'a bound that is not a number: cannot be compared': [
      [C(N, 'gt', 'five')],
      [C(N, 'gt', '1')],
      { kind: 'clash', key: N, family: 'lower', message: 'the bounds on `attributes.code` cannot be compared: not a number' },
    ],
    'other families and keys are added at the end, in order': [
      [C('level', 'gte', 'warn'), C(K, 'contains', 'api')],
      [C('level', 'in', ['error']), C(K, 'regex', '/api/.*'), C(N, 'lt', '5')],
      where([C('level', 'gte', 'warn'), C(K, 'contains', 'api'), C('level', 'in', ['error']), C(K, 'regex', '/api/.*'), C(N, 'lt', '5')]),
    ],
    'the combined condition keeps its place': [
      [C('level', 'gte', 'warn'), C(K, 'in', ['a', 'b']), C(N, 'gt', '1')],
      [C(K, 'in', ['b'])],
      where([C('level', 'gte', 'warn'), C(K, 'in', ['b']), C(N, 'gt', '1')]),
    ],
  };
  for (const [name, [base, extra, want]] of Object.entries(pairs)) it(name, () => expect(combineConditions(base, extra)).toEqual(want));

  it('never changes what it is given', () => {
    const base = [C(K, 'in', ['a', 'b'])];
    combineConditions(base, [C(K, 'in', ['a'])]);
    expect(base).toEqual([C(K, 'in', ['a', 'b'])]);
  });
});

describe('placing a condition', () => {
  const svc = C('resource.attributes.service.name', 'in', ['a']);
  const lvl = C('level', 'gte', 'warn');
  const w = [svc, lvl];

  it('adds a condition of a new slot at the end', () => {
    expect(placeCondition(w, C(K, 'contains', 'x'))).toEqual({ kind: 'placed', where: [svc, lvl, C(K, 'contains', 'x')] });
  });

  it('reports a second condition of one family on a key instead of replacing it', () => {
    const next = C('resource.attributes.service.name', 'not_in', ['b']);
    expect(placeCondition(w, next)).toEqual({
      kind: 'clash',
      existing: svc,
      index: 0,
      family: 'set',
      edited: C('resource.attributes.service.name', 'not_in', ['a']),
    });
    expect(placeCondition(w, C('level', 'gt', 'info'))).toMatchObject({ kind: 'clash', existing: lvl, index: 1, family: 'lower', edited: C('level', 'gt', 'warn') });
  });

  it('places the same condition again as a no-op', () => {
    expect(placeCondition(w, C('level', 'gte', 'warn'))).toEqual({ kind: 'placed', where: w });
  });

  it('replaces the condition it edits, in place, also under another operator of its family', () => {
    expect(placeCondition(w, C('resource.attributes.service.name', 'not_in', ['a']), svc)).toEqual({
      kind: 'placed',
      where: [C('resource.attributes.service.name', 'not_in', ['a']), lvl],
    });
  });

  it('reports an edit that moves into a slot another condition holds', () => {
    const edited = C('level', 'lt', 'error');
    const w2 = [svc, lvl, edited];
    expect(placeCondition(w2, C('level', 'gte', 'info'), edited)).toMatchObject({ kind: 'clash', existing: lvl, index: 1 });
  });

  it('replaces when asked to (today’s rule)', () => {
    expect(replaceCondition(w, C('resource.attributes.service.name', 'not_in', ['b']))).toEqual([C('resource.attributes.service.name', 'not_in', ['b']), lvl]);
    expect(replaceCondition(w, C('level', 'gt', 'info'), svc)).toEqual([C('level', 'gt', 'info')]);
    expect(replaceCondition(w, C(K, 'regex', 'x'), lvl)).toEqual([svc, C(K, 'regex', 'x')]);
  });

  it('changes the operator only within its family', () => {
    expect(withOperator(C(N, 'gt', '1'), 'gte')).toEqual(C(N, 'gte', '1'));
    expect(() => withOperator(C(N, 'gt', '1'), 'lt')).toThrow();
  });
});

// ---------------------------------------------------------------------------
// The coordinator

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

class ManualClock implements Clock {
  t = 1000;
  now = () => this.t;
  setTimeout = () => 0;
  clearTimeout = () => {};
}

function scripted() {
  const calls: { request: StatsRequest; signal: AbortSignal; answer(a: StatsAnswer): Promise<void> }[] = [];
  const transport = ((_op: string, request: StatsRequest, signal: AbortSignal) =>
    new Promise((resolve) => {
      calls.push({ request, signal, answer: async (a) => (resolve(a), await settle()) });
    })) as unknown as Transport;
  const c = new StatsCoordinator({ transport, clock: new ManualClock(), publishOutcome: false, pageNow: () => 42 });
  return { c, calls };
}

const TL = { step: 100, origin: 0 };

describe('the coordinator combines a section’s extra conditions with the page’s', () => {
  it('sends one condition per key and family', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [C('level', 'gte', 'warn'), C('resource.attributes.service.name', 'in', ['a', 'b'])] });
    c.register({ timeline: TL, also: [C('level', 'gte', 'error')] });
    c.register({ timeline: { ...TL, by: 'level' }, also: [C('resource.attributes.service.name', 'in', ['b'])] });
    await settle();
    const wheres = calls.map((x) => x.request.query.where);
    expect(wheres).toContainEqual([C('level', 'gte', 'error'), C('resource.attributes.service.name', 'in', ['a', 'b'])]);
    expect(wheres).toContainEqual([C('level', 'gte', 'warn'), C('resource.attributes.service.name', 'in', ['b'])]);
  });

  it('answers zero without asking when nothing can match, live included', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [C('resource.attributes.service.name', 'in', ['a'])] });
    const s = { timeline: TL, also: [C('resource.attributes.service.name', 'in', ['b'])] };
    c.register(s);
    await settle();
    await settle();
    expect(calls).toHaveLength(0);
    expect(c.view(s)).toMatchObject({ state: { kind: 'complete' }, data: { step: 100, origin: 0, buckets: [] }, window: { after: 0, before: 4800 } });
    c.refreshHead(4700, 4900, 4800);
    await settle();
    await settle();
    expect(calls).toHaveLength(0);
    expect(c.view(s)).toMatchObject({ data: { buckets: [] }, window: { after: 100, before: 4900 }, head: { at: 42, state: { kind: 'complete' } } });
  });

  it('fails a section whose extra conditions cannot be combined, with words, and asks nothing', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 0, before: 4800, where: [C('body', 'contains', 'timeout')] });
    const s = { timeline: TL, also: [C('body', 'contains', 'error')] };
    c.register(s);
    await settle();
    await settle();
    expect(calls).toHaveLength(0);
    const v = c.view(s);
    expect(v.state).toMatchObject({
      kind: 'failed',
      message: 'This count cannot be made: two `contains` conditions on `body` cannot be combined into one. Extra conditions of the `contains` and `regex` families are not supported.',
    });
    // Nothing to refresh while live.
    c.refreshHead(4700, 4900, 4800);
    expect(calls).toHaveLength(0);
    expect(c.view(s).head).toBeNull();
  });

  it('refreshes the head of a timeline with extra conditions, under the combined conditions', async () => {
    const { c, calls } = scripted();
    c.setQuery({ after: 1000, before: 1500, where: [C('level', 'gte', 'warn')] });
    const s = { timeline: TL, also: [C('level', 'gte', 'error')] };
    c.register(s);
    await settle();
    await calls[0]!.answer({ status: { complete: true, covered: { after: 1000, before: 1500 }, settled_before: 0 }, timeline: { ...TL, buckets: [{ start: 1400, end: 1500, count: 2 }] } });
    c.refreshHead(1450, 1600, 500);
    expect(calls[1]!.request).toEqual({ op: 'stats', query: { after: 1400, before: 1600, where: [C('level', 'gte', 'error')] }, timeline: TL });
    await calls[1]!.answer({
      status: { complete: true, covered: { after: 1400, before: 1600 }, settled_before: 0 },
      timeline: { ...TL, buckets: [{ start: 1400, end: 1500, count: 3 }, { start: 1500, end: 1600, count: 1 }] },
    });
    const v = c.view<TimelineAnswer>(s);
    expect(v.data!.buckets.map((b) => [b.start, b.count])).toEqual([[1400, 3], [1500, 1]]);
    expect(v.head).toEqual({ at: 42, state: { kind: 'complete' } });
  });
});

// ---------------------------------------------------------------------------
// The services view's sections against the fake plugin

describe('the services view’s counts under a page that filters level or service (fake plugin)', () => {
  const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
  const NOW_S = Math.floor(NOW / 1000);
  const SVC = 'resource.attributes.service.name';

  function fakeTransport(ctx: FakeContext): Transport {
    return async (op, request) => {
      const r = handle(request, ctx);
      if (r.status === 400) throw new ApiError({ kind: 'rejected', error: JSON.parse(r.body).error });
      if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
      const body = JSON.parse(r.body);
      expect(validateAnswer(op, body)).toEqual([]);
      body.status.took_ms = 0;
      return pageShape(op, body) as never;
    };
  }

  function until(c: StatsCoordinator, ok: () => boolean): Promise<void> {
    return new Promise((resolve, reject) => {
      const check = () => {
        if (ok()) {
          off();
          resolve();
        }
      };
      const off = c.subscribe(() => {
        try {
          check();
        } catch (e) {
          reject(e);
        }
      });
      check();
    });
  }

  const settled = (c: StatsCoordinator, s: { timeline: TimelineRequest; also?: Condition[] }) => () => {
    const v = c.view(s);
    if (v.state.kind === 'failed') throw new Error(v.state.message);
    return !v.hasMore && (v.state.kind === 'complete' || v.state.kind === 'incomplete');
  };

  const total = (t: TimelineAnswer | null | undefined) => (t?.buckets ?? []).reduce((n, b) => n + b.count, 0);
  const byService = (t: TimelineAnswer | null | undefined) => {
    const m = new Map<string | null, number>();
    for (const b of t?.buckets ?? []) for (const [v, n] of b.by ?? []) m.set(v, (m.get(v) ?? 0) + n);
    return m;
  };

  const pages: Record<string, Condition[]> = {
    'level is at least warn': [C('level', 'gte', 'warn')],
    'one service': [C(SVC, 'in', ['checkout'])],
    'level is at least warn, and one service': [C('level', 'gte', 'warn'), C(SVC, 'in', ['checkout'])],
    'level is at least fatal': [C('level', 'gte', 'fatal')],
  };

  for (const [name, page] of Object.entries(pages))
    it(`errors and an expanded service give the truth: ${name}`, async () => {
      const ctx: FakeContext = { scenario: 'default', seed: 7, nowMs: NOW };
      const c = new StatsCoordinator({ transport: fakeTransport(ctx), publishOutcome: false, pageNow: () => ctx.nowMs });
      const query: Query = { after: NOW_S - 6 * 3600, before: NOW_S + 1, where: page };
      const timeline = { step: 600, origin: 0, by: SVC };
      const errors = { timeline, also: [C('level', 'gte', 'error')] };
      const expanded = { timeline: { step: 600, origin: 0, by: 'level' }, also: [C(SVC, 'in', ['checkout'])] };
      c.setQuery(query);
      c.register({ timeline });
      c.register(errors);
      c.register(expanded);
      await until(c, () => settled(c, { timeline })() && settled(c, errors)() && settled(c, expanded)());

      const truthOf = (where: Condition[], t: TimelineRequest) => truth(ctx, { op: 'stats', query: { ...query, where }, timeline: t } as never).timeline;
      const lvl = page.find((x) => x.key === 'level');
      const errorWhere = [...page.filter((x) => x.key !== 'level'), lvl && lvl.op === 'gte' && lvl.value === 'fatal' ? lvl : C('level', 'gte', 'error')];
      const expandedWhere = [...page.filter((x) => x.key !== SVC), C(SVC, 'in', ['checkout'])];
      expect(byService(c.view<TimelineAnswer>(errors).data)).toEqual(byService(truthOf(errorWhere, timeline)));
      expect(total(c.view<TimelineAnswer>(errors).data)).toBeGreaterThan(0);
      expect(total(c.view<TimelineAnswer>(expanded).data)).toBe(total(truthOf(expandedWhere, expanded.timeline)));
      expect(total(c.view<TimelineAnswer>(expanded).data)).toBeGreaterThan(0);
      c.dispose();
    });

  it('an expanded service the page excludes counts zero, without a refusal', async () => {
    const ctx: FakeContext = { scenario: 'default', seed: 7, nowMs: NOW };
    const c = new StatsCoordinator({ transport: fakeTransport(ctx), publishOutcome: false, pageNow: () => ctx.nowMs });
    c.setQuery({ after: NOW_S - 3600, before: NOW_S + 1, where: [C(SVC, 'in', ['checkout'])] });
    const expanded = { timeline: { step: 600, origin: 0 }, also: [C(SVC, 'in', ['cart'])] };
    c.register(expanded);
    await until(c, settled(c, expanded));
    expect(c.view(expanded)).toMatchObject({ state: { kind: 'complete' }, data: { buckets: [] } });
    c.dispose();
  });

  it('while live, the errors column’s head moves to the truth', async () => {
    const ctx: FakeContext = { scenario: 'live', seed: 7, nowMs: NOW };
    const c = new StatsCoordinator({ transport: fakeTransport(ctx), publishOutcome: false, pageNow: () => ctx.nowMs });
    const range = 3600;
    const errors = { timeline: { step: 60, origin: 0, by: SVC }, also: [C('level', 'gte', 'error')] };
    const page = [C('level', 'gte', 'warn')];
    c.setQuery({ after: NOW_S + 1 - range, before: NOW_S + 1, where: page });
    c.register(errors);
    await until(c, settled(c, errors));
    const before = total(c.view<TimelineAnswer>(errors).data);

    ctx.nowMs = NOW + 120_000;
    const to = NOW_S + 121;
    c.refreshHead(NOW_S - 60, to, range);
    await until(c, () => c.view(errors).head?.at === ctx.nowMs);
    const want = truth(ctx, { op: 'stats', query: { after: to - range, before: to, where: [C('level', 'gte', 'error')] }, timeline: errors.timeline } as never).timeline!;
    const got = c.view<TimelineAnswer>(errors).data!;
    const from = Math.floor((NOW_S - 60) / 60) * 60;
    expect(got.buckets.filter((b) => b.start >= from)).toEqual(want.buckets.filter((b) => b.start >= from));
    expect(total(got)).not.toBe(before);
    c.dispose();
  });

  it('the fake refuses what the coordinator never sends', () => {
    const ctx: FakeContext = { scenario: 'small', seed: 7, nowMs: NOW };
    const r = handle(
      { op: 'stats', query: { after: NOW_S - 3600, before: NOW_S, where: [C('level', 'gte', 'warn'), C('level', 'gte', 'error')] }, timeline: { step: 600, origin: 0 } },
      ctx,
    );
    expect([r.status, JSON.parse(r.body).error.code]).toEqual([400, 'repeated_condition']);
  });

  it('a section key stays the same for the same extra conditions', () => {
    expect(sectionKey({ timeline: TL, also: [C('level', 'gte', 'error')] })).toBe(sectionKey({ timeline: TL, also: [C('level', 'gte', 'error')] }));
  });
});
