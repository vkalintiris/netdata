import { describe, expect, it, vi } from 'vitest';

// Long windows over generated data; a loaded machine must not turn slow into failed.
vi.setConfig({ testTimeout: 60_000 });
import { ApiError, type Transport } from '../api/client';
import { PartsRunner, rowsSpec, statsSpec, type PartOp, type PartSpec, type PartsSnapshot } from '../api/parts';
import { validateAnswer, validateErrorBody } from '../api/validate';
import { parseNanos, type Condition, type OpName, type Query, type StatsAnswer, type TextQuery } from '../api/wire';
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
    return body;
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

describe('stats parts add up to the truth', () => {
  for (const [name, q] of Object.entries(QUESTIONS)) {
    it(name, async () => {
      const query: Query = { ...W(q.hours), where: q.where ?? [], ...(q.text ? { text: q.text } : {}) };
      const values = [{ key: 'level' }, { key: 'resource.attributes.service.name' }, { key: 'attributes.http.request.method' }];
      const request = { op: 'stats' as const, query, timeline: { step: 3600, origin: 0, by: 'level' }, values };
      const s = await runToEnd(statsSpec, request);
      const t = truth(ctx(), request);
      expect(s.parts).toBeGreaterThan(q.hours >= 24 ? 1 : 0);
      expect(totalOf(s.data!.timeline)).toBe(totalOf(t.timeline));
      expect(s.data!.timeline!.buckets).toEqual(t.timeline!.buckets);
      for (const v of t.values!) {
        const got = s.data!.values.find((x) => x.key === v.key)!;
        expect(got.countable).toBe(v.countable);
        if (!got.countable || !v.countable) continue;
        expect({ matches: got.matches, null: got.null, values: got.values }).toEqual({ matches: v.matches, null: v.null, values: v.values });
      }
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

  it('reports issues: failed files, unavailable remote files, uncounted and uncountable keys', async () => {
    const request = {
      op: 'stats' as const,
      query: { ...W(72), where: [] },
      timeline: { step: 3600, origin: 0, by: 'attributes.user.id' },
      values: [{ key: 'attributes.request.id' }, { key: 'attributes.user.id' }],
    };
    const s = await runToEnd(statsSpec, request);
    const kinds = new Set(s.issues.map((i) => i.kind + ('key' in i ? `:${i.key}` : '')));
    expect(kinds).toEqual(new Set(['source_failed', 'remote_unavailable', 'uncounted:attributes.user.id']));
    expect(s.state.kind).toBe('incomplete');
    expect(s.data!.values.find((v) => v.key === 'attributes.request.id')).toMatchObject({ countable: false });
    expect(s.data!.timeline!.buckets.some((b) => (b.uncounted ?? 0) > 0)).toBe(true);
  });

  it('reports each failed file once, so the issues summed over parts are the truth', async () => {
    const request = { op: 'stats' as const, query: { ...W(72), where: [] }, timeline: { step: 3600, origin: 0 } };
    const s = await runToEnd(statsSpec, request);
    expect(s.parts).toBeGreaterThan(3);
    const fileIssues = (xs: { kind: string }[]) => xs.filter((i) => i.kind !== 'uncounted');
    expect(fileIssues(s.issues)).toEqual(fileIssues(truth(ctx(), request).status.issues ?? []));
    expect(s.issues.find((i) => i.kind === 'source_failed')).toMatchObject({ files: expect.any(Number) });

    // The same for a walk of rows, page by page, in both directions.
    for (const direction of ['backward', 'forward'] as const) {
      const runner = new PartsRunner(rowsSpec, { transport: fakeTransport(ctx()), budgetMs: Number.POSITIVE_INFINITY });
      const walked = await new Promise<PartsSnapshot<unknown>>((resolve) => {
        runner.subscribe(() => {
          const snap = runner.getSnapshot();
          if (!snap.hasMore && snap.state.kind !== 'loading' && snap.state.kind !== 'counting') resolve(snap);
        });
        runner.ask({ op: 'rows', query: { ...W(72), where: [] }, limit: 500, direction }, { target: Number.POSITIVE_INFINITY });
      });
      expect(fileIssues(walked.issues), direction).toEqual(fileIssues(s.issues));
    }
  }, 30_000);

  it('lists at most 200 values of the timeline field per call; the rest is unlisted, and parts add it', async () => {
    const request = { op: 'stats' as const, query: { ...W(24), where: [] }, timeline: { step: 3600, origin: 0, by: 'attributes.shard' } };
    const c = ctx({ scenario: 'wide' });
    const one = JSON.parse(handle({ ...request, next: fakeNext('stats', request.query, { before: NOW_S + 1, files: 640 }) }, c).body) as StatsAnswer;
    const values = new Set(one.timeline!.buckets.flatMap((b) => (b.by ?? []).map(([v]) => v)));
    expect(values.size).toBe(200);
    const unlisted = one.timeline!.buckets.reduce((s, b) => s + (b.unlisted ?? 0), 0);
    expect(unlisted).toBeGreaterThan(0);
    for (const b of one.timeline!.buckets) expect((b.by ?? []).reduce((s, [, n]) => s + n, 0) + (b.unlisted ?? 0)).toBe(b.count);
    const s = await runToEnd(statsSpec, request, c);
    // Smaller parts may each list every value they meet; added up, the listed values and `unlisted` still
    // make the bucket's count.
    for (const b of s.data!.timeline!.buckets) expect((b.by ?? []).reduce((n, [, k]) => n + k, 0) + (b.unlisted ?? 0)).toBe(b.count);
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

  it('answers 400 with where the request is wrong', () => {
    const bad = (body: unknown) => {
      const r = handle(body, ctx());
      expect(r.status).toBe(400);
      const e = JSON.parse(r.body);
      expect(validateErrorBody(e)).toEqual([]);
      return e.error.at;
    };
    const q = (where: unknown[]) => ({ op: 'stats', query: { ...W(1), where }, timeline: { step: 60, origin: 0 } });
    expect(bad(q([{ key: 'level', op: 'in', values: ['info'] }, { key: 'nope', op: 'in', values: ['x'] }]))).toBe('/query/where/1/key');
    expect(bad(q([{ key: 'attributes.a', op: 'regex', value: '(' }]))).toBe('/query/where/0/value');
    expect(bad(q([{ key: 'attributes.a', op: 'gt', value: 'ten' }]))).toBe('/query/where/0/value');
    expect(bad(q([{ key: 'trace_id', op: 'not_in', values: ['x'] }]))).toBe('/query/where/0/op');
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
    expect(handle(body, ctx({ scenario: 'failing', fail: 'unauthorized' })).status).toBe(401);
    expect(handle(body, ctx({ scenario: 'failing', fail: 'unreachable' })).drop).toBe(true);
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
