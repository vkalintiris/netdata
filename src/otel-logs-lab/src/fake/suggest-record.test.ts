// The fake's `suggest` and `record` follow the plugin as built (R6), and the page's merged view of
// `suggest` over any split into parts equals one call's list.
import { describe, expect, it, vi } from 'vitest';
import { ApiError, type Transport } from '../api/client';
import { PartsRunner, suggestSpec, type PartsSnapshot, type SuggestAcc } from '../api/parts';
import { validateAnswer } from '../api/validate';
import type { Query, SuggestAnswer, SuggestRequest } from '../api/wire';
import { HUGE_BODY_BYTES, NS_PER_S, dataset, hugeBody } from './data';
import { DISPLAY_MAX_BYTES, SUGGEST_FILES, handle, type FakeContext } from './plugin';

vi.setConfig({ testTimeout: 60_000 });

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const ctx = (over: Partial<FakeContext> = {}): FakeContext => ({ scenario: 'default', seed: 7, nowMs: NOW, ...over });
const W = (hours: number) => ({ after: NOW_S + 1 - hours * 3600, before: NOW_S + 1 });
const encoder = new TextEncoder();

function call(body: unknown, c = ctx()) {
  const r = handle(body, c);
  return { status: r.status, body: JSON.parse(r.body), delayMs: r.delayMs };
}

function suggestOnce(req: SuggestRequest, c = ctx()): SuggestAnswer {
  const r = call(req, c);
  expect(r.status).toBe(200);
  expect(validateAnswer('suggest', r.body)).toEqual([]);
  return r.body;
}

function fakeTransport(c: FakeContext, seen: SuggestAnswer[] = []): Transport {
  return (async (op: 'suggest', request: SuggestRequest) => {
    const r = handle(request, c);
    if (r.status === 400) throw new ApiError({ kind: 'rejected', error: JSON.parse(r.body).error });
    const body = JSON.parse(r.body);
    expect(validateAnswer(op, body)).toEqual([]);
    seen.push(body);
    return body;
  }) as unknown as Transport;
}

/** The question through the page's runner and `suggestSpec`, to its end. */
async function merged(req: SuggestRequest, c: FakeContext): Promise<{ snap: PartsSnapshot<SuggestAcc>; parts: SuggestAnswer[] }> {
  const parts: SuggestAnswer[] = [];
  const runner = new PartsRunner(suggestSpec, { transport: fakeTransport(c, parts), budgetMs: Number.POSITIVE_INFINITY });
  const snap = await new Promise<PartsSnapshot<SuggestAcc>>((resolve) => {
    runner.subscribe(() => {
      const s = runner.getSnapshot();
      if (s.state.kind === 'complete' || s.state.kind === 'incomplete' || s.state.kind === 'failed') resolve(s);
    });
    runner.ask(req);
  });
  return { snap, parts };
}

const one = (req: SuggestRequest) => suggestOnce(req, ctx({ suggestFiles: Number.POSITIVE_INFINITY }));
const asItems = (a: SuggestAnswer) => a.values.map((value, i) => ({ value, cut: (a.cut ?? []).includes(i) }));

describe('suggest, as the plugin built it', () => {
  it('lists values containing the term, case ignored, newest files first, each once', () => {
    const a = one({ op: 'suggest', ...W(24), key: 'resource.attributes.service.name', term: 'CH', limit: 50 });
    expect(a.values).toEqual(expect.arrayContaining(['checkout', 'search']));
    expect(a.values.every((v) => v.toLowerCase().includes('ch'))).toBe(true);
    expect(new Set(a.values).size).toBe(a.values.length);
    expect(a).toMatchObject({ truncated: false, status: { complete: true, covered: W(24), searched: [] } });
    expect(a.status.issues!.some((i) => i.kind === 'budget')).toBe(false);
  });

  it('matches upper-case and non-ASCII terms without case', () => {
    const upper = one({ op: 'suggest', ...W(72), key: 'attributes.geo.city', term: 'ÅLE', limit: 50 });
    expect(upper.values).toEqual(['ÅLESUND']);
    const lower = one({ op: 'suggest', ...W(72), key: 'attributes.geo.city', term: 'üNÏ', limit: 50 });
    expect(lower.values).toEqual(['Ünïcode-Größe']);
    const oslo = one({ op: 'suggest', ...W(72), key: 'attributes.geo.city', term: 'oslo', limit: 50 });
    expect(oslo.values).toEqual(['OSLO']);
  });

  it('lists values over 256 bytes cut at a character boundary, one entry per first 256 bytes, named in `cut`', () => {
    const a = one({ op: 'suggest', ...W(72), key: 'attributes.url.full', term: 'tracking', limit: 200 });
    expect(a.cut).toBeDefined();
    expect(a.cut).toEqual(a.values.map((_, i) => i));
    for (const v of a.values) expect(encoder.encode(v).length).toBeLessThanOrEqual(DISPLAY_MAX_BYTES);
    // The long URLs differ only after their first 256 bytes, by route: a few entries for many values.
    expect(a.values.length).toBeLessThanOrEqual(7);
    const short = one({ op: 'suggest', ...W(72), key: 'attributes.url.full', term: 'page=', limit: 200 });
    expect(short.values.some((v, i) => !(short.cut ?? []).includes(i) && v.endsWith('page=3'))).toBe(true);
  });

  it('a full list: `truncated`, complete over the whole window, no `next`', () => {
    const a = suggestOnce({ op: 'suggest', ...W(72), key: 'attributes.user.id', term: '', limit: 20 });
    expect(a.values).toHaveLength(20);
    expect(a).toMatchObject({ truncated: true, status: { complete: true, covered: W(72) } });
    expect(a.status.next).toBeUndefined();
  });

  it('a key no file has: empty and complete; an unknown name and the id columns are refused', () => {
    expect(one({ op: 'suggest', ...W(6), key: 'attributes.no.such.key', term: '', limit: 10 })).toMatchObject({ values: [], truncated: false, status: { complete: true } });
    const unknown = call({ op: 'suggest', ...W(6), key: 'nope', term: '', limit: 10 });
    expect([unknown.status, unknown.body.error.code, unknown.body.error.at]).toEqual([400, 'unknown_key', '/key']);
    for (const key of ['trace_id', 'span_id']) {
      const r = call({ op: 'suggest', ...W(6), key, term: '', limit: 10 });
      expect([r.status, r.body.error.code, r.body.error.at, r.body.error.message]).toEqual([400, 'key_not_allowed', '/key', `\`${key}\` has no completion`]);
    }
  });

  it('level: the fixed list with `unknown`, filtered, without reading files', () => {
    expect(suggestOnce({ op: 'suggest', ...W(6), key: 'level', term: 'N', limit: 10 }).values).toEqual(['info', 'warn', 'unknown']);
  });

  it('stops at its deadline after the newest second, with `next`, a `budget` issue and 250 ms', () => {
    const r = call({ op: 'suggest', ...W(72), key: 'attributes.http.route', term: '', limit: 50 });
    const a = r.body as SuggestAnswer;
    expect(a.status.complete).toBe(false);
    expect(a.status.next).toMatchObject({ v: 1, op: 'suggest' });
    expect(a.status.issues!.filter((i) => i.kind === 'budget')).toEqual([{ kind: 'budget', detail: 'the walk stopped at its deadline; `next` continues it' }]);
    expect(a.status.covered!.before).toBe(W(72).before);
    expect(a.status.covered!.after).toBeGreaterThan(W(72).after);
    expect(r.delayMs).toBe(250);
    expect(a.status.took_ms).toBe(250);
    // The default data has more files than one call reads: a list in several parts, visible in a browser.
    const files = 36 * 72;
    expect(files).toBeGreaterThan(2 * SUGGEST_FILES);
  });

  it('a continuation is the same request plus `next`; anything else is refused', () => {
    const req = { op: 'suggest', ...W(72), key: 'attributes.http.route', term: '', limit: 50 };
    const a = call(req).body as SuggestAnswer;
    const b = call({ ...req, next: a.status.next });
    expect(b.status).toBe(200);
    expect((b.body as SuggestAnswer).status.covered!.before).toBe(a.status.covered!.after);
    const other = call({ ...req, term: 'x', next: a.status.next });
    expect([other.status, other.body.error.code]).toEqual([400, 'invalid_next']);
  });

  it('says files in remote storage once, by the call that covers them', () => {
    const c = ctx({ suggestFiles: 300 });
    const req: SuggestRequest = { op: 'suggest', ...W(72), key: 'attributes.code.function', term: '', limit: 50 };
    const all = one(req);
    const remoteOnce = all.status.issues!.filter((i) => i.kind === 'remote_unavailable');
    return merged(req, c).then(({ snap }) => {
      expect(snap.issues.filter((i) => i.kind === 'remote_unavailable')).toEqual(remoteOnce);
      expect(snap.issues.some((i) => i.kind === 'budget')).toBe(false);
    });
  });

  it('the merged view over any split into parts equals one call’s list', async () => {
    const cases: SuggestRequest[] = [
      { op: 'suggest', ...W(72), key: 'attributes.http.route', term: '', limit: 50 },
      { op: 'suggest', ...W(72), key: 'attributes.url.full', term: 'TRACK', limit: 200 },
      { op: 'suggest', ...W(72), key: 'attributes.user.id', term: '12', limit: 30 },
      { op: 'suggest', ...W(72), key: 'attributes.geo.city', term: 'ö', limit: 3 },
      { op: 'suggest', ...W(24), key: 'resource.attributes.service.name', term: '', limit: 10 },
      { op: 'suggest', ...W(24), key: 'attributes.no.such.key', term: '', limit: 10 },
    ];
    for (const req of cases) {
      const whole = one(req);
      // Each call of the fake walks every file of the window: small parts only over the short window.
      const splits = req.before - req.after > 24 * 3600 ? [97, 401, 1500] : [7, 60];
      for (const files of splits) {
        const { snap, parts } = await merged(req, ctx({ suggestFiles: files }));
        expect(snap.data!.items).toEqual(asItems(whole));
        expect(snap.data!.full).toBe(whole.truncated);
        expect(snap.state.kind === 'complete' || snap.state.kind === 'incomplete').toBe(true);
        if (!whole.truncated && whole.values.length > 0) expect(parts.length).toBeGreaterThan(1);
      }
    }
  });
});

describe('record, as the plugin built it', () => {
  const ds = dataset('default', 7);
  const hour = Math.floor(NOW_S / 3600) - 3;

  it('found: the row whole, indices 0, its resource and scope', () => {
    const query: Query = { ...W(72), where: [{ key: 'body', op: 'contains', value: 'IllegalStateException' }] };
    const row = call({ op: 'rows', query, limit: 1, direction: 'backward' }).body.rows[0];
    const r = call({ op: 'record', id: row.id }).body;
    expect(validateAnswer('record', r)).toEqual([]);
    expect(r.record).toMatchObject({ id: row.id, resource: 0, scope: 0 });
    expect(r.record.body.length).toBeGreaterThan(16 * 1024);
    expect(r.record.cut).toBeUndefined();
  });

  it('gone: a file the fake does not have, an hour without data, a rank its file has no row for', () => {
    const rec = ds.block(1, hour).records[0]!;
    const ids = [
      `${rec.t}.99.0`,
      `${BigInt(NOW_S - 80 * 3600) * NS_PER_S}.0.0`,
      `${rec.t}.${rec.svc}.${rec.rank + 50}`,
    ];
    for (const id of ids) expect(call({ op: 'record', id }).body).toEqual({ gone: true });
  });

  it('unreadable: a marked record, and a corrupt or remote-only file, answer their issues', () => {
    const marked = ds.block(0, hour).records.find((r) => r.lab === 'unreadable')!;
    const a = call({ op: 'record', id: marked.id }).body;
    expect(validateAnswer('record', a)).toEqual([]);
    expect(a).toEqual({ issues: [{ kind: 'source_failed', files: 1, detail: 'simulated: the file could not be read' }] });
    // Rows of the same file are listed: only `record` cannot read it.
    const listed = call({ op: 'rows', query: { ...W(72), where: [{ key: 'attributes.lab.case', op: 'in', values: ['unreadable'] }] }, limit: 5, direction: 'backward' }).body.rows;
    expect(listed.length).toBeGreaterThan(0);
    const { first, last } = ds.hours(NOW);
    let corrupt: string | null = null;
    let remote: string | null = null;
    for (let h = first; h <= last && (!corrupt || !remote); h++)
      for (let svc = 0; svc < ds.services.length; svc++) {
        const b = ds.block(svc, h);
        const r = b.records.find((x) => x.arrivalMs <= NOW);
        if (!r) continue;
        if (b.corrupt) corrupt ??= r.id;
        if (b.remote) remote ??= r.id;
      }
    expect(call({ op: 'record', id: corrupt! }).body).toEqual({ issues: [{ kind: 'source_failed', files: 1, detail: 'simulated corruption' }] });
    expect(call({ op: 'record', id: remote! }).body).toEqual({ issues: [{ kind: 'remote_unavailable', files: 1, detail: 'the download failed' }] });
  });

  it('a megabyte body: whole in `record`, cut in `rows`', () => {
    const marked = ds.block(0, hour).records.find((r) => r.lab === 'megabyte-body')!;
    const r = call({ op: 'record', id: marked.id }).body;
    expect(validateAnswer('record', r)).toEqual([]);
    expect(r.record.body.length).toBeGreaterThanOrEqual(HUGE_BODY_BYTES);
    expect(r.record.body.startsWith('java.lang.OutOfMemoryError')).toBe(true);
    const rows = call({ op: 'rows', query: { ...W(72), where: [{ key: 'attributes.lab.case', op: 'in', values: ['megabyte-body'] }] }, limit: 3, direction: 'backward' }).body.rows;
    expect(rows.length).toBe(3);
    for (const row of rows) {
      expect(row.cut).toEqual([['body', r.record.body.length]]);
      expect(r.record.body.startsWith(row.body)).toBe(true);
    }
  });

  it('a record too large to answer whole (R11): cut at one length with its full size, or `too_large`', () => {
    const cutOne = ds.block(0, hour).records.find((r) => r.lab === 'cut-record')!;
    const r = call({ op: 'record', id: cutOne.id }).body;
    expect(validateAnswer('record', r)).toEqual([]);
    expect(r.record.cut).toEqual([['body', new TextEncoder().encode(hugeBody(cutOne)).length]]);
    expect(r.record.body.length).toBeLessThan(HUGE_BODY_BYTES);
    const big = ds.block(0, hour).records.find((x) => x.lab === 'too-large')!;
    const t = call({ op: 'record', id: big.id }).body;
    expect(validateAnswer('record', t)).toEqual([]);
    expect(t.issues.map((i: { kind: string; bytes: number }) => [i.kind, i.bytes])).toEqual([['too_large', 9_002_776]]);
  });

  it('a JSON text body: nested objects, a long array, long strings; whole in `record`', () => {
    const marked = ds.block(0, hour).records.find((r) => r.lab === 'json-body')!;
    const r = call({ op: 'record', id: marked.id }).body;
    expect(validateAnswer('record', r)).toEqual([]);
    const json = JSON.parse(r.record.body);
    expect(json.order.items).toHaveLength(300);
    expect(json.trace.depth.one.two.three.four.five).toBe('deep');
    expect(json.note.length).toBeGreaterThan(1500);
    expect(r.record.fields).toContainEqual(['attributes.lab.case', 'json-body']);
    const rows = call({ op: 'rows', query: { ...W(6), where: [{ key: 'attributes.lab.case', op: 'in', values: ['json-body'] }] }, limit: 10, direction: 'backward' }).body.rows;
    expect(rows.length).toBeGreaterThan(0);
  });

  it('values that start with =, +, - and @ (the download’s CSV rule)', () => {
    const marked = ds.block(0, hour).records.find((r) => r.lab === 'formula-values')!;
    const r = call({ op: 'record', id: marked.id }).body;
    const firsts: string[] = [];
    for (const [, v] of r.record.fields as [string, string][]) if ('=+-@'.includes(v[0]!)) firsts.push(v[0]!);
    expect(firsts.sort()).toEqual(['+', '-', '=', '@']);
    expect(r.record.fields).toContainEqual(['attributes.lab.case', 'formula-values']);
  });

  it('the records drawn before the marked ones stay as they were', () => {
    const records = ds.block(0, hour).records;
    expect(records.slice(0, 6).map((r) => r.lab)).toEqual(['megabyte-body', 'unreadable', 'json-body', 'formula-values', 'cut-record', 'too-large']);
    expect(records.slice(6).every((r) => r.lab === undefined)).toBe(true);
    expect(ds.block(1, hour).records.every((r) => r.lab === undefined)).toBe(true);
  });

  it('a malformed id is refused', () => {
    const r = call({ op: 'record', id: 'nope' });
    expect([r.status, r.body.error.code, r.body.error.at]).toEqual([400, 'invalid_id', '/id']);
  });
});
