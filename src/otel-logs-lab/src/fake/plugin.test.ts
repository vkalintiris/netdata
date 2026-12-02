import { describe, expect, it, vi } from 'vitest';

// Long windows over generated data; a loaded machine must not turn slow into failed.
vi.setConfig({ testTimeout: 60_000 });
import { ApiError, pageShape, type Transport } from '../api/client';
import { PartsRunner, rowsSpec, statsSpec, type MergedValues, type PartOp, type PartSpec, type PartsSnapshot, type RowsAcc } from '../api/parts';
import { StatsCoordinator } from '../state/stats';
import { validateAnswer, validateErrorBody } from '../api/validate';
import { issueWords } from '../lib/coverage';
import { parseNanos, type Condition, type OpName, type Query, type StatsAnswer, type StatsRequest, type TextQuery, type TimelineRequest } from '../api/wire';
import { dataset, NS_PER_S } from './data';
import { fakeNext, handle, truth, type FakeContext } from './plugin';
import { fieldMap, compileQuery, matches } from './match';

// A fixed clock: the data the fake shows depends on it.
const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const ctx = (over: Partial<FakeContext> = {}): FakeContext => ({ scenario: 'default', seed: 7, nowMs: NOW, ...over });

/** The fake answering in-process, through the same failure mapping as the page's client. */
function fakeTransport(c: FakeContext): Transport {
  return async (op, request) => {
    const r = handle(request, c);
    if (r.status === 400) throw new ApiError({ kind: 'rejected', error: JSON.parse(r.body).error });
    if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
    const body = JSON.parse(r.body);
    const problems = validateAnswer(op, body);
    if (problems.length > 0) throw new ApiError({ kind: 'drift', problems });
    return pageShape(op, body) as never;
  };
}

/** Runs a question to its end through the real runner, continuing past the 20-second rule. */
async function runToEnd<O extends PartOp, Acc>(spec: PartSpec<O, Acc>, request: Parameters<PartsRunner<O, Acc>['ask']>[0], c = ctx()) {
  const runner = new PartsRunner(spec, { transport: fakeTransport(c), budgetMs: Number.POSITIVE_INFINITY });
  let resolve!: (s: PartsSnapshot<Acc>) => void;
  const done = new Promise<PartsSnapshot<Acc>>((r) => (resolve = r));
  runner.subscribe(() => {
    const s = runner.getSnapshot();
    if (s.state.kind === 'complete' || s.state.kind === 'incomplete' || s.state.kind === 'failed') resolve(s);
  });
  runner.ask(request);
  return done;
}

/**
 * A question asked through the statistics coordinator, each call taking `files` files (the fake's `next`
 * is readable to its tests): the merged timeline and values, the values' uncounted records, and the calls.
 */
/** A merged value without what depends on how the window was split into calls. */
function splitFree(v: MergedValues) {
  if (!v.countable) return v;
  const { uncountableParts: _parts, distinctAtLeast: _distinct, ...rest } = v;
  return rest;
}

async function coordinated(query: Query, timeline: TimelineRequest, keys: string[], files: number, c = ctx()) {
  let calls = 0;
  const inner = fakeTransport(c);
  const transport = (async (op: OpName, request: unknown, signal: AbortSignal) => {
    calls++;
    const r = request as StatsRequest;
    const next = r.next ? { ...r.next, files } : fakeNext('stats', r.query, { before: r.query.before, files });
    const a = (await inner(op, { ...r, next } as never, signal)) as StatsAnswer;
    // The fake's server time would trip the 20-second rule over hundreds of calls.
    a.status.took_ms = 0;
    return a;
  }) as Transport;
  const coordinator = new StatsCoordinator({ transport, publishOutcome: false, pageNow: () => 0 });
  const sections = [{ timeline }, ...keys.map((values) => ({ values }))];
  for (const s of sections) coordinator.register(s);
  coordinator.setQuery(query);
  const done = () =>
    sections.every((s) => {
      const v = coordinator.view(s);
      return !v.hasMore && (v.state.kind === 'complete' || v.state.kind === 'incomplete');
    });
  await new Promise<void>((resolve, reject) => {
    const check = () => {
      const failed = sections.map((s) => coordinator.view(s).state).find((x) => x.kind === 'failed');
      if (failed) reject(new Error(JSON.stringify(failed)));
      else if (done()) resolve();
    };
    coordinator.subscribe(check);
    check();
  });
  const records = coordinator.view({ timeline }).issues.flatMap((i) => (i.kind === 'uncounted' ? [[i.section, i.key, i.records]] : []));
  for (const k of keys)
    for (const i of coordinator.view({ values: k }).issues) if (i.kind === 'uncounted') records.push([i.section, i.key, i.records]);
  const result = {
    timeline: coordinator.view<StatsAnswer['timeline']>({ timeline }).data ?? null,
    values: keys.map((k) => coordinator.view<MergedValues>({ values: k }).data!),
    records,
    calls,
  };
  coordinator.dispose();
  return result;
}

const W = (hours: number): Pick<Query, 'after' | 'before'> => ({ after: NOW_S - hours * 3600, before: NOW_S + 1 });

const totalOf = (t: StatsAnswer['timeline'] | null | undefined) => (t?.buckets ?? []).reduce((s, b) => s + b.count, 0);

const QUESTIONS: Record<string, { hours: number; where?: Condition[]; text?: TextQuery }> = {
  'everything, three days': { hours: 72 },
  'a service, a day': { hours: 24, where: [{ key: 'resource.attributes.service.name', op: 'in', values: ['checkout', 'cart'] }] },
  'level at least warn': { hours: 30, where: [{ key: 'level', op: 'gte', value: 'warn' }] },
  'not a value, records without it included': { hours: 12, where: [{ key: 'attributes.http.request.method', op: 'not_in', values: ['GET'] }] },
  'field missing': { hours: 12, where: [{ key: 'attributes.http.route', op: 'in', values: [null] }] },
  'field set, numeric bound': {
    hours: 12,
    where: [
      { key: 'attributes.http.route', op: 'not_in', values: [null] },
      { key: 'attributes.http.response.status_code', op: 'gte', value: '500' },
    ],
  },
  'regex and contains': {
    hours: 12,
    where: [
      { key: 'attributes.code.function', op: 'regex', value: '(load|sync).*' },
      { key: 'resource.attributes.host.name', op: 'contains', value: 'N0' },
    ],
  },
  'text contains in body': { hours: 24, text: { value: 'TIMEOUT', match: 'contains', scope: 'body' } },
  'text equals anywhere': { hours: 24, text: { value: 'connection_refused', match: 'equals', scope: 'all' } },
};

/** An answer as the page holds it once added: one bucket per slot, series sorted, values merged. */
const merged = (request: StatsRequest, answer: StatsAnswer) => statsSpec.add(statsSpec.empty(request), answer);

describe('stats parts add up to the truth', () => {
  for (const [name, q] of Object.entries(QUESTIONS)) {
    it(name, async () => {
      const query: Query = { ...W(q.hours), where: q.where ?? [], ...(q.text ? { text: q.text } : {}) };
      const values = [{ key: 'level' }, { key: 'resource.attributes.service.name' }, { key: 'attributes.http.request.method' }];
      const request = { op: 'stats' as const, query, timeline: { step: 3600, origin: 0, by: 'level' }, values };
      const s = await runToEnd(statsSpec, request);
      const t = merged(request, truth(ctx(), request));
      expect(s.parts).toBeGreaterThan(q.hours >= 24 ? 1 : 0);
      expect(totalOf(s.data!.timeline)).toBe(totalOf(t.timeline));
      expect(s.data!.timeline!.buckets).toEqual(t.timeline!.buckets);
      expect(s.data!.values).toEqual(t.values);
      // The conditions on a key leave that key's own values unfiltered.
      if (q.where?.[0]?.key === 'resource.attributes.service.name') {
        const own = s.data!.values.find((x) => x.key === 'resource.attributes.service.name')!;
        expect(own.countable && own.values.length).toBeGreaterThan(2);
      }
    });
  }

  it('matches a plain count of the generated records', () => {
    const query: Query = { ...W(6), where: [{ key: 'level', op: 'in', values: ['error', 'fatal'] }] };
    const ds = dataset('default', 7);
    const c = compileQuery(query);
    let n = 0;
    const { first, last } = ds.hours(NOW);
    for (let h = first; h <= last; h++)
      for (let svc = 0; svc < ds.services.length; svc++) {
        const b = ds.block(svc, h);
        if (b.corrupt || b.remote) continue;
        for (const r of b.records)
          if (r.arrivalMs <= NOW && r.tSec >= query.after && r.tSec < query.before && matches(ds, r, c.where, null)) n++;
      }
    expect(totalOf(truth(ctx(), { op: 'stats', query, timeline: { step: 600, origin: 0 } }).timeline)).toBe(n);
    expect(n).toBeGreaterThan(0);
  });

  it('reports issues: failed files, unavailable remote files, uncounted per section and key', async () => {
    const request = {
      op: 'stats' as const,
      query: { ...W(72), where: [] },
      timeline: { step: 3600, origin: 0, by: 'attributes.user.id' },
      values: [{ key: 'attributes.request.id' }, { key: 'attributes.user.id' }],
    };
    const s = await runToEnd(statsSpec, request);
    const kinds = new Set(s.issues.map((i) => i.kind + ('key' in i ? `:${i.section}:${i.key}` : '')));
    expect(kinds).toEqual(
      new Set(['source_failed', 'remote_unavailable', 'uncounted:timeline:attributes.user.id', 'uncounted:values:attributes.user.id', 'uncounted:values:attributes.request.id']),
    );
    expect(s.state.kind).toBe('incomplete');
    // Only the busy services carry `request.id`, and they hold too many values of it to count. As the plugin
    // does, the files without it count their records as "no value", so over all services it is countable.
    const id = s.data!.values.find((v) => v.key === 'attributes.request.id')!;
    const idIssue = s.issues.find((i) => i.kind === 'uncounted' && i.section === 'values' && i.key === 'attributes.request.id');
    expect(id).toMatchObject({ countable: true, values: [], uncounted: idIssue && 'records' in idIssue ? idIssue.records : -1 });
    expect(id.countable && id.null + id.uncounted).toBe(id.countable && id.matches);
    // `user.id` is counted in some files and not in others: its uncounted records are in its matches.
    const user = s.data!.values.find((v) => v.key === 'attributes.user.id')!;
    expect(user.countable && user.uncounted).toBeGreaterThan(0);
    expect(user.countable && user.matches).toBe(totalOf(s.data!.timeline));
    expect(s.data!.timeline!.buckets.some((b) => (b.uncounted ?? 0) > 0)).toBe(true);
  });

  it('says a key cannot be counted when no file with a match could count it', () => {
    const query: Query = { ...W(6), where: [{ key: 'resource.attributes.service.name', op: 'in', values: ['frontend'] }] };
    const a = JSON.parse(handle({ op: 'stats', query, values: [{ key: 'attributes.request.id' }] }, ctx()).body) as StatsAnswer;
    expect(validateAnswer('stats', a)).toEqual([]);
    expect(a.values).toEqual([{ key: 'attributes.request.id', countable: false, distinct_at_least: expect.any(Number) }]);
    const v = a.values![0]!;
    expect(!v.countable && v.distinct_at_least).toBeGreaterThan(32);
    // Its records are still said, in the issue of its section.
    expect(a.status.issues).toContainEqual(expect.objectContaining({ kind: 'uncounted', section: 'values', key: 'attributes.request.id' }));
  });

  it('counts the values of a key without its own conditions, the uncounted records in matches', () => {
    const key = 'attributes.http.request.method';
    const query: Query = { ...W(12), where: [{ key, op: 'in', values: ['POST'] }] };
    const a = truth(ctx(), { op: 'stats', query, timeline: { step: 3600, origin: 0 }, values: [{ key }] });
    const all = truth(ctx(), { op: 'stats', query: { ...query, where: [] }, timeline: { step: 3600, origin: 0 } });
    const v = a.values![0]!;
    expect(v.countable && v.values.map(([x]) => x).sort()).toEqual(['GET', 'POST', 'PUT']);
    expect(v.countable && v.matches).toBe(totalOf(all.timeline));
    expect(totalOf(a.timeline)).toBe(v.countable && v.values.find(([x]) => x === 'POST')![1]);
  });

  it('clips each bucket to the call, leaves out empty slots, and a slot two calls share comes in two pieces', () => {
    const request = { op: 'stats' as const, query: { ...W(30), where: [] }, timeline: { step: 7200, origin: 0, by: 'level' } };
    const answers: StatsAnswer[] = [];
    let next: unknown;
    for (let i = 0; i < 50; i++) {
      const a = JSON.parse(handle(next ? { ...request, next } : request, ctx()).body) as StatsAnswer;
      expect(validateAnswer('stats', a)).toEqual([]);
      answers.push(a);
      if (a.status.complete) break;
      next = a.status.next;
    }
    expect(answers.length).toBeGreaterThan(1);
    const pieces = new Map<number, number>();
    for (const a of answers) {
      const { after, before } = a.status.covered!;
      for (const b of a.timeline!.buckets) {
        expect(b.count).toBeGreaterThan(0);
        expect([b.start >= after, b.end <= before, b.start < b.end]).toEqual([true, true, true]);
        const slot = Math.floor(b.start / 7200);
        expect(Math.floor((b.end - 1) / 7200)).toBe(slot);
        pieces.set(slot, (pieces.get(slot) ?? 0) + 1);
        // `null` is last; the listed values follow the call's order.
        const nulls = b.by!.findIndex(([v]) => v === null);
        expect(nulls === -1 || nulls === b.by!.length - 1).toBe(true);
      }
    }
    expect([...pieces.values()].some((n) => n > 1)).toBe(true);
  });

  it('puts uncounted on every bucket of a call where a file cannot count by, even as 0', () => {
    const request = { op: 'stats' as const, query: { ...W(6), where: [] }, timeline: { step: 600, origin: 0, by: 'attributes.user.id' } };
    const a = JSON.parse(handle({ ...request, next: fakeNext('stats', request.query, { before: NOW_S + 1, files: 10_000 }) }, ctx()).body) as StatsAnswer;
    expect(validateAnswer('stats', a)).toEqual([]);
    const counts = a.timeline!.buckets.map((b) => b.uncounted);
    expect(counts.every((n) => typeof n === 'number')).toBe(true);
    expect(counts.some((n) => n! > 0)).toBe(true);
    expect(a.status.issues).toContainEqual(expect.objectContaining({ kind: 'uncounted', section: 'timeline', key: 'attributes.user.id' }));
    // Without a breakdown that cannot be counted, no bucket carries it.
    const lv = JSON.parse(handle({ ...request, timeline: { ...request.timeline, by: 'level' } }, ctx()).body) as StatsAnswer;
    expect(lv.timeline!.buckets.every((b) => !('uncounted' in b) && !('unlisted' in b))).toBe(true);
  });

  it('reports each failed file once, so the issues summed over parts are the truth', async () => {
    // Files are reported whatever the conditions match, so a selective question walks every file of three
    // days in a few dozen pages instead of the 180 of every record: pages that end on a row and pages that
    // end at the file budget both occur.
    const query: Query = { ...W(72), where: [{ key: 'level', op: 'in', values: ['error', 'fatal'] }] };
    const request = { op: 'stats' as const, query, timeline: { step: 3600, origin: 0 } };
    const s = await runToEnd(statsSpec, request);
    expect(s.parts).toBeGreaterThan(3);
    const fileIssues = (xs: { kind: string }[]) => xs.filter((i) => i.kind !== 'uncounted');
    expect(fileIssues(s.issues)).toEqual(fileIssues(truth(ctx(), request).status.issues ?? []));
    const failed = s.issues.find((i) => i.kind === 'source_failed')!;
    expect(failed).toMatchObject({ files: expect.any(Number) });
    // The detail is the cause alone: the page's words already say the file could not be read.
    expect(issueWords(failed)).toMatch(/^[\d,]+ files? could not be read \(simulated corruption\)$/);

    // The same for a walk of rows, page by page, in both directions.
    for (const direction of ['backward', 'forward'] as const) {
      const runner = new PartsRunner(rowsSpec, { transport: fakeTransport(ctx()), budgetMs: Number.POSITIVE_INFINITY });
      const walked = await new Promise<PartsSnapshot<unknown>>((resolve) => {
        runner.subscribe(() => {
          const snap = runner.getSnapshot();
          if (!snap.hasMore && snap.state.kind !== 'loading' && snap.state.kind !== 'counting') resolve(snap);
        });
        runner.ask({ op: 'rows', query, limit: 500, direction }, { target: Number.POSITIVE_INFINITY });
      });
      expect(walked.parts, direction).toBeGreaterThan(3);
      expect((walked.data as RowsAcc).rows.length, direction).toBeGreaterThan(500);
      expect(fileIssues(walked.issues), direction).toEqual(fileIssues(s.issues));
    }
  });

  it('lists at most 200 values of the timeline field per call, in its order; the rest is unlisted on every bucket', async () => {
    const request = { op: 'stats' as const, query: { ...W(24), where: [] }, timeline: { step: 3600, origin: 0, by: 'attributes.shard' } };
    const c = ctx({ scenario: 'wide' });
    const one = JSON.parse(handle({ ...request, next: fakeNext('stats', request.query, { before: NOW_S + 1, files: 640 }) }, c).body) as StatsAnswer;
    expect(validateAnswer('stats', one)).toEqual([]);
    const totals = new Map<string, number>();
    for (const b of one.timeline!.buckets) for (const [v, n] of b.by ?? []) totals.set(v!, (totals.get(v!) ?? 0) + n);
    expect(totals.size).toBe(200);
    expect(one.timeline!.buckets.every((b) => typeof b.unlisted === 'number')).toBe(true);
    expect(one.timeline!.buckets.reduce((s, b) => s + b.unlisted!, 0)).toBeGreaterThan(0);
    for (const b of one.timeline!.buckets) {
      expect((b.by ?? []).reduce((s, [, n]) => s + n, 0) + b.unlisted!).toBe(b.count);
      // Each bucket lists in the call's order: most matches in the call, then by value.
      const order = (b.by ?? []).map(([v]) => [-totals.get(v!)!, v!] as const);
      expect(order).toEqual([...order].sort((x, y) => x[0] - y[0] || (x[1] < y[1] ? -1 : 1)));
    }
    // Even the first call of a walk lists only 200: the field has more values than that in every call.
    const first = JSON.parse(handle(request, c).body) as StatsAnswer;
    expect(first.timeline!.buckets.reduce((s, b) => s + b.unlisted!, 0)).toBeGreaterThan(0);
    const s = await runToEnd(statsSpec, request, c);
    // Added up, the listed values and `unlisted` still make each slot's count.
    for (const b of s.data!.timeline!.buckets) expect((b.by ?? []).reduce((n, [, k]) => n + k, 0) + (b.unlisted ?? 0)).toBe(b.count);
  });

  it("the coordinator's merged result over any split into calls equals one call's", async () => {
    const query: Query = { ...W(4), where: [{ key: 'attributes.http.request.method', op: 'not_in', values: ['PUT'] }] };
    const timeline = { step: 1800, origin: 0, by: 'resource.attributes.service.name' };
    const keys = ['level', 'resource.attributes.service.name', 'attributes.http.request.method', 'attributes.thread.name', 'attributes.request.id'];
    const one = await coordinated(query, timeline, keys, 100_000);
    expect(one.calls).toBe(1);
    for (const files of [1, 3, 10]) {
      const split = await coordinated(query, timeline, keys, files);
      expect(split.calls, `${files} files per call`).toBeGreaterThan(3);
      expect(split.timeline, `${files} files per call`).toEqual(one.timeline);
      // Which calls could not count a key at all depends on the split (the plugin judges per call); the
      // counts, "no value" and the uncounted records do not.
      expect(split.values.map(splitFree), `${files} files per call`).toEqual(one.values.map(splitFree));
      expect(split.records, `${files} files per call`).toEqual(one.records);
    }

    // A key counted in some files and not in others (the busy services hold too many users to count).
    const hour: Query = { ...W(1), where: [] };
    const users = await coordinated(hour, { step: 600, origin: 0 }, ['attributes.user.id'], 100_000);
    expect(users.values[0]).toMatchObject({ countable: true, truncated: false, uncounted: expect.any(Number) });
    expect(users.values[0]!.uncounted).toBeGreaterThan(0);
    for (const files of [1, 4]) {
      const split = await coordinated(hour, { step: 600, origin: 0 }, ['attributes.user.id'], files);
      expect(split.values.map(splitFree)).toEqual(users.values.map(splitFree));
      expect(split.records).toEqual(users.records);
    }

    // A breakdown with more than 200 values and files that cannot count it: the listing differs per split,
    // but each slot's count, its uncounted records, and its listed series plus `unlisted` do not.
    const wide = { ...timeline, by: 'attributes.user.id' };
    const slots = (t: StatsAnswer['timeline'] | null) =>
      t!.buckets.map((b) => [b.start, b.count, b.uncounted ?? 0, (b.by ?? []).reduce((n, [, k]) => n + k, 0) + (b.unlisted ?? 0)]);
    const whole = await coordinated(query, wide, [], 100_000);
    expect(whole.timeline!.buckets.some((b) => (b.unlisted ?? 0) > 0 && (b.uncounted ?? 0) > 0)).toBe(true);
    for (const files of [1, 7]) expect(slots((await coordinated(query, wide, [], files)).timeline)).toEqual(slots(whole.timeline));
  });

  it('marks a long range of hourly values as truncated', async () => {
    const request = { op: 'stats' as const, query: { ...W(72), where: [] }, values: [{ key: 'attributes.session.bucket' }] };
    const r = handle({ ...request, next: fakeNext('stats', request.query, { before: NOW_S - 3600, files: 640 }) }, ctx());
    const part = JSON.parse(r.body) as StatsAnswer;
    expect(part.values![0]).toMatchObject({ countable: true, truncated: true });
  });
});

describe('rows', () => {
  /** Every visible matching record in the window, newest first: what the pages must give. */
  function scan(query: Query): string[] {
    const ds = dataset('default', 7);
    const c = compileQuery(query);
    const out: { id: string; t: bigint; svc: number; rank: number }[] = [];
    const { first, last } = ds.hours(NOW);
    for (let h = first; h <= last; h++)
      for (let svc = 0; svc < ds.services.length; svc++) {
        const b = ds.block(svc, h);
        if (b.corrupt || b.remote) continue;
        for (const r of b.records)
          if (r.arrivalMs <= NOW && r.tSec >= query.after && r.tSec < query.before && matches(ds, r, c.where, c.text)) out.push(r);
      }
    out.sort((a, b) => (a.t < b.t ? 1 : a.t > b.t ? -1 : b.svc - a.svc || b.rank - a.rank));
    return out.map((r) => r.id);
  }

  const cases: Record<string, Query> = {
    'common matches': { ...W(3), where: [] },
    'rare matches over a long range': { ...W(72), where: [{ key: 'level', op: 'in', values: ['fatal'] }, { key: 'resource.attributes.service.name', op: 'in', values: ['ledger'] }] },
    'no match': { ...W(24), where: [{ key: 'attributes.http.route', op: 'in', values: ['/nowhere'] }] },
  };

  for (const [name, query] of Object.entries(cases)) {
    it(`walked page by page, gives every row once in order: ${name}`, async () => {
      const s = await runToEnd(rowsSpec, { op: 'rows', query, limit: 500, direction: 'backward' });
      // One question with a huge target walks the whole window.
      const all = await (async () => {
        const runner = new PartsRunner(rowsSpec, { transport: fakeTransport(ctx()), budgetMs: Number.POSITIVE_INFINITY });
        return new Promise<string[]>((resolve) => {
          runner.subscribe(() => {
            const snap = runner.getSnapshot();
            if (snap.state.kind === 'failed') throw new Error(snap.state.message);
            if (!snap.hasMore && snap.state.kind !== 'loading' && snap.state.kind !== 'counting') resolve(snap.data?.rows.map((r) => r.id) ?? []);
          });
          runner.ask({ op: 'rows', query, limit: 37, direction: 'backward' }, { target: Number.POSITIVE_INFINITY });
        });
      })();
      expect(all).toEqual(scan(query));
      expect(s.state.kind === 'complete' || s.state.kind === 'incomplete').toBe(true);
    });
  }

  it('walks forward from an instant, oldest first, from its first row (>= t)', async () => {
    const query: Query = { ...W(2), where: [] };
    const all = scan(query).reverse();
    const mid = all[Math.floor(all.length / 2)]!;
    const t = mid.split('.')[0]!;
    const r = JSON.parse(handle({ op: 'rows', query, limit: 5, direction: 'forward', anchor: { time: t } }, ctx()).body);
    const startAt = all.findIndex((id) => id.split('.')[0] === t);
    expect(r.rows.map((x: { id: string }) => x.id)).toEqual(all.slice(startAt, startAt + 5));
  });

  it('continues after an anchor row, exclusive', () => {
    const query: Query = { ...W(2), where: [] };
    const all = scan(query);
    const r = JSON.parse(handle({ op: 'rows', query, limit: 3, direction: 'backward', anchor: { id: all[10]! } }, ctx()).body);
    expect(r.rows.map((x: { id: string }) => x.id)).toEqual(all.slice(11, 14));
  });

  it('the empty scenario: a node that never received logs answers every operation with nothing', () => {
    const c = ctx({ scenario: 'empty' });
    const ask = (body: object) => JSON.parse(handle(body, c).body);
    const query = { ...W(24), where: [] };
    expect(ask({ op: 'fields', after: 1, before: NOW_S + 1, limit: 1 }).fields).toEqual([]);
    expect(ask({ op: 'rows', query, limit: 10, direction: 'backward' }).rows).toEqual([]);
    const st = ask({ op: 'stats', query, timeline: { step: 3600, origin: 0 } });
    expect(st.timeline.buckets).toEqual([]);
    for (const [op, body] of [
      ['fields', { op: 'fields', after: 1, before: NOW_S + 1, limit: 1 }],
      ['rows', { op: 'rows', query, limit: 10, direction: 'backward' }],
      ['stats', { op: 'stats', query, timeline: { step: 3600, origin: 0 } }],
    ] as const)
      expect(validateAnswer(op, ask(body))).toEqual([]);
  });

  it('the drift scenario: answers carry an unknown member and a member of the wrong type', () => {
    const c = ctx({ scenario: 'drift' });
    const body = JSON.parse(handle({ op: 'stats', query: { ...W(1), where: [] }, timeline: { step: 600, origin: 0 } }, c).body);
    const problems = validateAnswer('stats', body);
    expect(problems.some((p) => p.includes('unexpected_member'))).toBe(true);
    expect(problems.some((p) => p.includes('complete'))).toBe(true);
  });

  it("takes the anchor row into the page only with inclusive, in that direction", () => {
    const query: Query = { ...W(2), where: [] };
    const all = scan(query);
    const page = (direction: 'backward' | 'forward', anchor: object, limit = 3) =>
      JSON.parse(handle({ op: 'rows', query, limit, direction, anchor }, ctx()).body).rows.map((x: { id: string }) => x.id) as string[];
    expect(page('backward', { id: all[10]!, inclusive: true })).toEqual(all.slice(10, 13));
    // A forward page is in page order: oldest first.
    expect(page('forward', { id: all[10]!, inclusive: true })).toEqual([all[10], all[9], all[8]]);
    expect(page('forward', { id: all[10]! })).toEqual([all[9], all[8], all[7]]);
  });

  it('splits the rows around an instant exactly, with either value of inclusive on both sides', () => {
    const query: Query = { ...W(2), where: [] };
    const all = scan(query);
    const ask = (direction: 'backward' | 'forward', anchor: object) =>
      JSON.parse(handle({ op: 'rows', query, limit: 500, direction, anchor }, ctx()).body).rows.map((x: { id: string }) => x.id) as string[];
    // An instant several rows share.
    const tOf = (id: string) => id.split('.')[0]!;
    const shared = all.find((id, i) => i > 0 && tOf(all[i - 1]!) === tOf(id))!;
    const t = tOf(shared);
    const atT = all.filter((id) => tOf(id) === t);
    expect(atT.length).toBeGreaterThan(1);
    const i = all.indexOf(atT[0]!);
    const j = all.indexOf(atT[atT.length - 1]!);
    // Default: backward `< t`, forward `>= t`. Inclusive: backward `<= t`, forward `> t`.
    const cases = { false: { back: all.slice(j + 1), fwd: all.slice(0, j + 1).reverse() }, true: { back: all.slice(i), fwd: all.slice(0, i).reverse() } };
    for (const inclusive of [false, true]) {
      const back = ask('backward', { time: t, inclusive });
      const fwd = ask('forward', { time: t, inclusive });
      const want = cases[String(inclusive) as 'false' | 'true'];
      expect(back.slice(0, 20)).toEqual(want.back.slice(0, 20));
      expect(fwd.slice(0, 20)).toEqual(want.fwd.slice(0, 20));
      expect(fwd.slice(-20)).toEqual(want.fwd.slice(-20));
      // Without `inclusive` the instant's rows are on the forward side; with it, on the backward side.
      expect(atT.every((id) => (inclusive ? back : fwd).includes(id))).toBe(true);
      expect(atT.some((id) => (inclusive ? fwd : back).includes(id))).toBe(false);
    }
  });

  it('continues with next alone over crowded seconds, both ways, never repeating or skipping a row', () => {
    const query: Query = { ...W(1), where: [] };
    const all = scan(query);
    const tOf = (id: string) => id.split('.')[0]!;
    expect(all.some((id, i) => i > 0 && tOf(all[i - 1]!) === tOf(id))).toBe(true);
    for (const direction of ['backward', 'forward'] as const) {
      const request = { op: 'rows', query, limit: 2, direction, max_bytes: 4096 };
      const got: string[] = [];
      let next: unknown;
      let lastCovered: { after: number; before: number } | null = null;
      for (let call = 0; call < 5000; call++) {
        const a = JSON.parse(handle(next ? { ...request, next } : request, ctx()).body);
        expect(validateAnswer('rows', a)).toEqual([]);
        got.push(...a.rows.map((r: { id: string }) => r.id));
        // Covered parts are whole seconds that join without overlap.
        if (lastCovered) expect(direction === 'backward' ? a.status.covered.before : a.status.covered.after).toBe(direction === 'backward' ? lastCovered.after : lastCovered.before);
        lastCovered = a.status.covered;
        if (a.status.complete) break;
        next = a.status.next;
        expect(next).toMatchObject({ v: 1, op: 'rows' });
      }
      expect(got).toEqual(direction === 'backward' ? all : [...all].reverse());
    }
  });

  it('continues a page cut by max_bytes with next alone', () => {
    const query: Query = { ...W(1), where: [] };
    const all = scan(query).slice(0, 40);
    const request = { op: 'rows', query, limit: 40, direction: 'backward', max_bytes: 1024 };
    const got: string[] = [];
    let next: unknown;
    while (got.length < 40) {
      const a = JSON.parse(handle(next ? { ...request, next } : request, ctx()).body);
      expect(a.rows.length).toBeGreaterThan(0);
      expect(a.rows.length).toBeLessThan(40);
      got.push(...a.rows.map((r: { id: string }) => r.id));
      next = a.status.next;
    }
    expect(got.slice(0, 40)).toEqual(all);
  });

  it('reports anchor_gone for an anchor whose file is gone, and continues from its place', () => {
    const query: Query = { ...W(2), where: [] };
    const all = scan(query);
    const [t] = all[10]!.split('.');
    // The fake has no service 999: its file is gone.
    const a = JSON.parse(handle({ op: 'rows', query, limit: 3, direction: 'backward', anchor: { id: `${t}.999.0` } }, ctx()).body);
    expect(a.status.issues).toContainEqual(expect.objectContaining({ kind: 'anchor_gone' }));
    expect(a.rows.map((r: { id: string }) => r.id)).toEqual(all.slice(10, 13));
    expect(validateAnswer('rows', a)).toEqual([]);
  });

  it('refuses an anchor outside the window and a next of another operation or query', () => {
    const query: Query = { ...W(2), where: [] };
    const out = handle({ op: 'rows', query, limit: 3, direction: 'backward', anchor: { time: String(BigInt(NOW_S - 10 * 3600) * 1_000_000_000n) } }, ctx());
    expect(out.status).toBe(400);
    const other = handle({ op: 'rows', query, limit: 3, direction: 'backward', next: fakeNext('stats', query, { before: NOW_S }) }, ctx());
    expect(JSON.parse(other.body).error.code).toBe('invalid_next');
  });

  it('sends rows as the plugin does: severity_number as text, no ingested time, scopes with null', () => {
    const query: Query = { ...W(3), where: [] };
    const a = JSON.parse(handle({ op: 'rows', query, limit: 500, direction: 'backward' }, ctx()).body);
    expect(validateAnswer('rows', a)).toEqual([]);
    const sev = a.rows.find((r: { severity_number?: unknown }) => r.severity_number !== undefined);
    expect(typeof sev.severity_number).toBe('string');
    expect(a.rows.every((r: { t_source: string }) => r.t_source === 'record' || r.t_source === 'observed')).toBe(true);
    const observed = a.rows.find((r: { t_source: string }) => r.t_source === 'observed');
    expect(observed.observed).toBe(observed.t);
    expect(a.scopes.some((s: { version: unknown }) => s.version === null)).toBe(true);
  });

  it('cuts long values and keeps a page within its byte budget, with at least one row', () => {
    const query: Query = { ...W(72), where: [{ key: 'body', op: 'contains', value: 'IllegalStateException' }] };
    const r = JSON.parse(handle({ op: 'rows', query, limit: 50, direction: 'backward', max_bytes: 4096 }, ctx()).body);
    expect(r.rows).toHaveLength(1);
    expect(r.rows[0].cut[0][0]).toBe('body');
    expect(r.rows[0].cut[0][1]).toBeGreaterThan(16 * 1024);
    expect(r.status.searched).toContain('body');
  });

  it('shows rows that arrive late, with times before the newest row', () => {
    const query: Query = { after: NOW_S - 600, before: NOW_S + 120, where: [] };
    const ids = (nowMs: number) => new Set(JSON.parse(handle({ op: 'rows', query, limit: 500, direction: 'backward' }, ctx({ nowMs })).body).rows.map((r: { id: string }) => r.id));
    const before = ids(NOW);
    const after = ids(NOW + 60_000);
    const newest = [...before].map((id) => parseNanos((id as string).split('.')[0]!)).reduce((a, b) => (a > b ? a : b));
    const late = [...after].filter((id) => !before.has(id) && parseNanos((id as string).split('.')[0]!) < newest);
    expect(late.length).toBeGreaterThan(0);
    expect([...after].length).toBeGreaterThan(before.size);
  });
});

describe('the other operations and the failures', () => {
  it('fields: sorted by services, with kinds, classes, matched and truncated', () => {
    const r = JSON.parse(handle({ op: 'fields', ...W(24), limit: 20_000 }, ctx()).body);
    expect(validateAnswer('fields', r)).toEqual([]);
    expect(r.fields[0].services).toBe(r.services);
    expect(r).toMatchObject({ matched: r.fields.length, truncated: false });
    const byKey = new Map(r.fields.map((f: { key: string }) => [f.key, f]));
    expect(byKey.get('attributes.http.response.status_code')).toMatchObject({ kinds: ['int'] });
    expect(byKey.get('attributes.request.id')).toMatchObject({ class: 'high', services: 2 });
    expect(byKey.get('level')).toMatchObject({ class: 'low', kinds: ['str'] });
    const cut = JSON.parse(handle({ op: 'fields', ...W(24), limit: 5 }, ctx()).body);
    expect(cut).toMatchObject({ matched: r.fields.length, truncated: true });
    expect(cut.fields).toHaveLength(5);
    const some = JSON.parse(handle({ op: 'fields', ...W(24), limit: 1000, term: 'POD' }, ctx()).body);
    expect(some.fields.map((f: { key: string }) => f.key)).toEqual(['resource.attributes.k8s.pod.name']);
    const one = JSON.parse(handle({ op: 'fields', ...W(24), limit: 1000, where: [{ key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] }] }, ctx()).body);
    expect(one.services).toBe(1);
    // As the plugin, `fields` refuses any other condition.
    const refused = handle({ op: 'fields', ...W(24), limit: 10, where: [{ key: 'level', op: 'in', values: ['error'] }] }, ctx());
    expect([refused.status, JSON.parse(refused.body).error.at]).toEqual([400, '/where/0']);
  });

  it('fields: walks the files newest first in parts, as the plugin, each part with a budget issue and next', () => {
    // 36 services over 72 hours: more files than one part reads.
    const body = { op: 'fields', ...W(72), limit: 20_000 };
    const first = JSON.parse(handle(body, ctx()).body);
    expect(validateAnswer('fields', first)).toEqual([]);
    expect(first.status.complete).toBe(false);
    expect(first.status.issues.map((i: { kind: string }) => i.kind)).toContain('budget');
    expect(first.status.covered.before).toBe(body.before);
    let next = first.status.next;
    let parts = 1;
    let last = first;
    while (next) {
      last = JSON.parse(handle({ ...body, next }, ctx()).body);
      expect(last.status.covered.before).toBeLessThanOrEqual(first.status.covered.after);
      next = last.status.next;
      parts++;
    }
    expect(parts).toBeGreaterThan(1);
    expect(last.status).toMatchObject({ complete: true, covered: { after: body.after } });
    const other = handle({ ...body, limit: 10, next: first.status.next }, ctx());
    expect(other.status).toBe(400);
  });

  it('suggest: values of a key containing the term; the fixed list for level', () => {
    const r = JSON.parse(handle({ op: 'suggest', ...W(24), key: 'resource.attributes.service.name', term: 'CH', limit: 10 }, ctx()).body);
    expect(validateAnswer('suggest', r)).toEqual([]);
    expect(r.values).toEqual(expect.arrayContaining(['checkout', 'search']));
    const l = JSON.parse(handle({ op: 'suggest', ...W(24), key: 'level', term: 'e', limit: 10 }, ctx()).body);
    expect(l.values).toEqual(['trace', 'debug', 'error']);
  });

  it('record: whole values, and gone for a record that no longer exists', () => {
    const query: Query = { ...W(72), where: [{ key: 'body', op: 'contains', value: 'IllegalStateException' }] };
    const row = JSON.parse(handle({ op: 'rows', query, limit: 1, direction: 'backward' }, ctx()).body).rows[0];
    const r = JSON.parse(handle({ op: 'record', id: row.id }, ctx()).body);
    expect(validateAnswer('record', r)).toEqual([]);
    expect(r.record.body.length).toBeGreaterThan(16 * 1024);
    expect(r.record.cut).toBeUndefined();
    const oldId = `${BigInt(NOW_S - 80 * 3600) * NS_PER_S}.0.0`;
    expect(JSON.parse(handle({ op: 'record', id: oldId }, ctx()).body)).toEqual({ gone: true });
  });

  // A plan error points at the condition, as the plugin's do (`refusals.test.ts` has the codes and words).
  it('answers 400 with where the request is wrong', () => {
    const bad = (body: unknown) => {
      const r = handle(body, ctx());
      expect(r.status).toBe(400);
      const e = JSON.parse(r.body);
      expect(validateErrorBody(e)).toEqual([]);
      return e.error.at;
    };
    const q = (where: unknown[]) => ({ op: 'stats', query: { ...W(1), where }, timeline: { step: 60, origin: 0 } });
    expect(bad(q([{ key: 'level', op: 'in', values: ['info'] }, { key: 'nope', op: 'in', values: ['x'] }]))).toBe('/query/where/1');
    expect(bad(q([{ key: 'attributes.a', op: 'regex', value: '(' }]))).toBe('/query/where/0');
    expect(bad(q([{ key: 'attributes.a', op: 'gt', value: 'ten' }]))).toBe('/query/where/0');
    expect(bad(q([{ key: 'trace_id', op: 'not_in', values: ['x'] }]))).toBe('/query/where/0');
    expect(bad(q([{ key: 'attributes.a', op: 'in', values: ['x'] }, { key: 'attributes.a', op: 'not_in', values: ['y'] }]))).toBe('/query/where/1');
    expect(bad({ op: 'rows', query: { ...W(1), where: [] }, limit: 501, direction: 'backward' })).toBe('/limit');
    expect(bad({ op: 'nope' })).toBe('/op');
  });

  it('names the conditions it searched instead of looking up', () => {
    const query: Query = {
      ...W(6),
      where: [
        { key: 'attributes.user.id', op: 'not_in', values: [null] },
        { key: 'resource.attributes.service.name', op: 'in', values: ['gateway'] },
      ],
      text: { value: 'x', match: 'contains', scope: 'body' },
    };
    const r = JSON.parse(handle({ op: 'stats', query, timeline: { step: 60, origin: 0 } }, ctx()).body);
    expect(r.status.searched).toEqual(['text', 'attributes.user.id']);
  });

  it('busy: answers busy twice per request, then the answer', () => {
    const body = { op: 'fields', ...W(1), limit: 3 };
    const c = ctx({ scenario: 'busy' });
    expect(JSON.parse(handle(body, c).body)).toEqual({ status: { busy: true, retry_after_ms: 200 } });
    expect(JSON.parse(handle(body, c).body).status.busy).toBe(true);
    expect(JSON.parse(handle(body, c).body).fields).toHaveLength(3);
  });

  it('failing: continuations fail; every call fails the chosen way', () => {
    const c = ctx({ scenario: 'failing' });
    const body = { op: 'stats', query: { ...W(72), where: [] }, timeline: { step: 3600, origin: 0 } };
    const first = JSON.parse(handle(body, c).body);
    expect(handle({ ...body, next: first.status.next }, c).status).toBe(500);
    // As the real agent: 412 and its error body, with or without a token (L3a).
    const refused = handle(body, ctx({ scenario: 'failing', fail: 'unauthorized' }));
    expect([refused.status, refused.headers?.['x-lab-token'], JSON.parse(refused.body).status]).toEqual([412, 'sent', 412]);
    expect(handle(body, ctx({ scenario: 'failing', fail: 'no_token' })).headers?.['x-lab-token']).toBe('missing');
    // The plugin's handler error: the bridge's body, which the page does not retry.
    expect(JSON.parse(handle(body, ctx({ scenario: 'failing', fail: 'handler' })).body)).toEqual({ error: 'function handler error: otel-logs: the store could not be read', status: 500 });
    expect(handle(body, ctx({ scenario: 'failing', fail: 'unreachable' })).drop).toBe(true);
  });

  it('refuses a body that is not an object as the real bridge does, in the agent\'s error shape', () => {
    for (const raw of [null, [1, 2], 'x']) {
      const r = handle(raw, ctx({}));
      expect(r.status).toBe(400);
      expect(Object.keys(JSON.parse(r.body)).sort()).toEqual(['errorMessage', 'status']);
    }
  });

  it('every answer of every scenario matches the wire', () => {
    const ops: [OpName, unknown][] = [
      ['rows', { op: 'rows', query: { ...W(6), where: [] }, limit: 50, direction: 'backward' }],
      ['stats', { op: 'stats', query: { ...W(6), where: [] }, timeline: { step: 600, origin: 0, by: 'level' }, values: [{ key: 'body.user.name' }] }],
      ['fields', { op: 'fields', ...W(6), limit: 100 }],
      ['suggest', { op: 'suggest', ...W(6), key: 'body.user.name', term: 'a', limit: 5 }],
    ];
    for (const scenario of ['default', 'small', 'wide'] as const)
      for (const [op, body] of ops) expect(validateAnswer(op, JSON.parse(handle(body, ctx({ scenario })).body)), `${scenario} ${op}`).toEqual([]);
  });

  it('generates realistic records: wide ones, map bodies, shared instants, several severity spellings', () => {
    const ds = dataset('wide', 7);
    const { last } = ds.hours(NOW);
    const recs = ds.services.flatMap((_, svc) => ds.block(svc, last - 1).records);
    expect(Math.max(...recs.map((r) => fieldMap(ds, r).size))).toBeGreaterThan(250);
    const def = dataset('default', 7);
    const all = def.services.flatMap((_, svc) => def.block(svc, last - 1).records);
    expect(all.some((r) => r.fields.some(([k]) => k.startsWith('body.')))).toBe(true);
    expect(all.some((r) => r.rank > 0)).toBe(true);
    expect(new Set(all.map((r) => r.severity_text).filter(Boolean)).size).toBeGreaterThan(8);
    expect(all.some((r) => r.level === null)).toBe(true);
    expect(new Set(def.resources.map((r) => r.find(([k]) => k === 'service.name')?.[1] ?? null))).toContain(null);
  });
});

describe('the live-slow scenario', () => {
  it("answers as `live` does, each answer taking 3 seconds, which its server time says", () => {
    const request = { op: 'stats' as const, query: { ...W(1), where: [] }, timeline: { step: 60, origin: 0 } };
    const live = handle(request, ctx({ scenario: 'live' }));
    const slow = handle(request, ctx({ scenario: 'live-slow' }));
    expect(slow.delayMs).toBe(3000);
    const a = JSON.parse(slow.body) as StatsAnswer;
    const b = JSON.parse(live.body) as StatsAnswer;
    expect(a.status.took_ms).toBe(3000);
    expect({ ...a, status: { ...a.status, took_ms: 0 } }).toEqual({ ...b, status: { ...b.status, took_ms: 0 } });
  });
});

describe('the unreadable-rows scenario (R10: a file whose rows cannot be read)', () => {
  const c = ctx({ scenario: 'unreadable-rows' });
  const ds = dataset('small', 7);
  const badHour = ds.hours(NOW).last - 1;

  /** Walks a question by `next` alone, as the page does. */
  function walk(direction: 'backward' | 'forward') {
    const request = { op: 'rows', query: { ...W(6), where: [] }, limit: 50, direction };
    const pages: { rows: { id: string; t: string }[]; issues: { kind: string; detail?: string }[]; next?: unknown }[] = [];
    let next: unknown;
    for (let i = 0; i < 500; i++) {
      const a = JSON.parse(handle(next ? { ...request, next } : request, c).body);
      expect(validateAnswer('rows', a)).toEqual([]);
      pages.push({ rows: a.rows, issues: a.status.issues, next: a.status.next });
      next = a.status.next;
      if (!next) break;
    }
    return pages;
  }

  for (const direction of ['backward', 'forward'] as const)
    it(`walks ${direction}: every other row once, in order; pages that lost rows are short and name the file`, () => {
      const pages = walk(direction);
      expect(pages.at(-1)!.next).toBeUndefined();
      const ids = pages.flatMap((p) => p.rows.map((r) => r.id));
      const want: string[] = [];
      for (let h = ds.hours(NOW).first; h <= ds.hours(NOW).last; h++)
        for (let svc = 0; svc < ds.services.length; svc++)
          for (const r of ds.block(svc, h).records)
            if (r.arrivalMs <= NOW && r.tSec >= W(6).after && r.tSec < W(6).before && !(svc === 1 && h === badHour)) want.push(r.id);
      expect(new Set(ids).size).toBe(ids.length);
      expect(ids.sort()).toEqual(want.sort());
      const naming = pages.filter((p) => p.issues.some((i) => i.kind === 'source_failed' && /cannot read its rows/.test(i.detail ?? '')));
      expect(naming.length).toBeGreaterThan(1);
      // A page that lost rows is short, yet the walk goes on.
      expect(naming.some((p) => p.rows.length < 50 && p.next !== undefined)).toBe(true);
    });
});
