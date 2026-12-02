// The answers recorded from the real plugin (`fixtures/`, `scripts/record-fixtures.mjs`): the validator must
// accept every one, and the request layer must add their parts up the way it adds up the fake's.

import { readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { refusalWords } from '../components/refusal';
import { StatsCoordinator } from '../state/stats';
import { ApiError, configureClient, callFunction, pageShape, type Transport } from './client';
import { PartsRunner, rowsSpec, stableStringify, statsSpec, suggestSpec, fieldsSpec, type Clock, type PartOp, type PartSpec } from './parts';
import { readRecord } from './record';
import { validateAnswer, validateErrorBody } from './validate';
import { parseNanos, type CountedValuesWire, type OpName, type Requests, type StatsAnswer, type StatsRequest, type StatsWireAnswer } from './wire';

interface Exchange {
  request: unknown;
  http: number;
  ms: number;
  answer: unknown;
}

interface Fixture {
  name: string;
  /** `live`: `qp` while streams wrote into it. */
  agent: 'qd' | 'qp' | 'live';
  op: OpName;
  shows: string;
  trimmed?: string[];
  exchanges: Exchange[];
}

const DIR = resolve(import.meta.dirname, '../../fixtures');
const FIXTURES: Fixture[] = readdirSync(DIR)
  .filter((f) => f.endsWith('.json'))
  .sort()
  .map((f) => JSON.parse(readFileSync(resolve(DIR, f), 'utf8')) as Fixture);

const fixture = (name: string): Fixture => {
  const f = FIXTURES.find((x) => x.name === name);
  if (!f) throw new Error(`no fixture ${name}`);
  return f;
};

/** The agent's own body for a request it cannot parse, before the plugin sees it. */
const isAgentError = (v: unknown) =>
  typeof v === 'object' && v !== null && typeof (v as { errorMessage?: unknown }).errorMessage === 'string';

describe('the recorded answers of the real plugin', () => {
  it('are there, for every operation', () => {
    const ops = new Set(FIXTURES.map((f) => f.op));
    expect([...ops].sort()).toEqual(['fields', 'record', 'rows', 'stats', 'suggest']);
  });

  for (const f of FIXTURES) {
    it(`${f.name}: every answer matches the wire`, () => {
      for (const [i, x] of f.exchanges.entries()) {
        const op = (typeof x.request === 'object' && x.request !== null && 'op' in x.request ? (x.request as { op: string }).op : f.op) as OpName;
        if (x.http === 200) expect(validateAnswer(op, x.answer), `${f.name}[${i}]`).toEqual([]);
        else {
          expect(x.http, `${f.name}[${i}]`).toBe(400);
          if (!isAgentError(x.answer)) expect(validateErrorBody(x.answer), `${f.name}[${i}]`).toEqual([]);
        }
      }
    });
  }

  it('hold no token, host or agent identity', () => {
    for (const f of FIXTURES) {
      const text = JSON.stringify(f);
      expect(text, f.name).not.toMatch(/bearer|authorization|127\.0\.0\.1|localhost/i);
      // Record ids carry the producing agent's machine and instance ids: the recorder replaces them.
      for (const m of text.matchAll(/[0-9a-f]{32}-[0-9a-f]{32}-\d{5}/g)) expect(m[0], f.name).toMatch(/^0{31}\d-0{31}\d-/);
    }
  });

  it('hold only scrubbed values outside the kept keys', () => {
    let seen = 0;
    for (const f of FIXTURES) {
      for (const v of scrubbedValues(f)) {
        seen++;
        expect(realContent(v), `${f.name}: ${v.slice(0, 120)}`).toBeNull();
      }
    }
    expect(seen).toBeGreaterThan(1000);
  });

  it('give one value the same stand-in everywhere', () => {
    const suggested = fixture('suggest-key').exchanges.flatMap((x) => (x.answer as { values: string[] }).values);
    const counted = (fixture('stats-values-low-mid-high').exchanges[0]!.answer as StatsAnswer).values!.find((v) => v.key === 'attributes.bgp.type');
    expect(suggested).toHaveLength(5);
    expect(new Set(suggested).size).toBe(5);
    expect(new Set((counted as { values: [string, number][] }).values.map(([v]) => v))).toEqual(new Set(suggested));
    const asked = (fixture('stats-condition-complete').exchanges[0]!.request as StatsRequest).query.where[0]!;
    for (const v of (asked as { values: string[] }).values) expect(suggested).toContain(v);
  });
});

/** Keys whose values the recorder keeps (`fixtures/README.md`, "Scrubbed values"). */
const KEPT_KEYS = new Set([
  'level', 'severity_text', 'severity_number', 'flags', 't_source', 'event_name', 'service.name', 'service.namespace',
  'resource.attributes.service.name', 'resource.attributes.service.namespace',
]);
const ROW_KEPT = new Set(['id', 't', 't_source', 'resource', 'scope', 'severity_text', 'severity_number', 'level', 'observed', 'event_name', 'flags', 'fields']);
const kept = (key: unknown) => typeof key === 'string' && KEPT_KEYS.has(key);

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj | undefined => (typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Obj) : undefined);
const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

/** Every value of a fixture that the recorder scrubs, found on its own from the wire's structure. */
function scrubbedValues(f: Fixture): string[] {
  const out: string[] = [];
  const pairs = (list: unknown) => {
    for (const p of Array.isArray(list) ? list : []) if (Array.isArray(p) && typeof p[1] === 'string' && !kept(p[0])) out.push(p[1]);
  };
  const conditions = (where: unknown) => {
    for (const c of Array.isArray(where) ? where : []) {
      const o = obj(c);
      if (!o || kept(o.key)) continue;
      if (typeof o.value === 'string') out.push(o.value);
      out.push(...strings(o.values));
    }
  };
  const row = (r: unknown) => {
    const o = obj(r);
    if (!o) return;
    pairs(o.fields);
    for (const [k, v] of Object.entries(o)) if (!ROW_KEPT.has(k) && typeof v === 'string') out.push(v);
  };
  const scope = (s: unknown) => {
    const o = obj(s);
    if (!o) return;
    if (typeof o.version === 'string') out.push(o.version);
    pairs(o.attributes);
  };
  for (const x of f.exchanges) {
    const q = obj(x.request);
    if (q) {
      conditions(obj(q.query)?.where);
      conditions(q.where);
      const text = obj(obj(q.query)?.text);
      if (typeof text?.value === 'string') out.push(text.value);
      if (q.op === 'suggest' && typeof q.term === 'string' && !kept(q.key)) out.push(q.term);
    }
    const a = obj(x.answer);
    if (!a || a.error || a.errorMessage) continue;
    for (const r of Array.isArray(a.rows) ? a.rows : []) row(r);
    row(a.record);
    for (const r of Array.isArray(a.resources) ? a.resources : []) pairs(r);
    pairs(a.resource);
    for (const s of Array.isArray(a.scopes) ? a.scopes : []) scope(s);
    scope(a.scope);
    const timeline = obj(a.timeline);
    if (timeline && !kept(timeline.by)) {
      for (const b of Array.isArray(timeline.buckets) ? timeline.buckets : []) {
        for (const p of Array.isArray(obj(b)?.by) ? (obj(b)!.by as unknown[]) : []) if (Array.isArray(p) && typeof p[0] === 'string') out.push(p[0]);
      }
    }
    if (q?.op === 'suggest') {
      if (!kept(q.key)) out.push(...strings(a.values));
    } else {
      for (const v of Array.isArray(a.values) ? a.values : []) {
        const o = obj(v);
        if (!o || kept(o.key)) continue;
        for (const p of Array.isArray(o.values) ? o.values : []) if (Array.isArray(p) && typeof p[0] === 'string') out.push(p[0]);
      }
    }
  }
  return out;
}

/** Letters of a stand-in: no vowel, so a real word, login or host almost never consists of them alone. */
const STAND_IN = /^[jkqvwxzJKQVWXZ0-9]*$/;
const lettersAreStandIns = (text: string) => STAND_IN.test(text.replace(/[^\p{L}\p{N}]/gu, ''));

/** What in a value looks like real content and not a stand-in, or null. */
function realContent(v: string): string | null {
  if (v.length <= 2 || v === 'true' || v === 'false' || v === 'null') return null;
  if (/github|githubusercontent|bsky/i.test(v)) return 'a third party\'s name';
  for (const m of v.matchAll(/did:plc:([A-Za-z0-9]+)/g)) if (!lettersAreStandIns(m[1]!)) return 'a DID';
  for (const m of v.matchAll(/https?:\/\/([^/\s"'?#]+)/g)) if (!lettersAreStandIns(m[1]!)) return 'a URL host';
  for (const m of v.matchAll(/[\w.+-]+@((?:[\w-]+\.)+[A-Za-z]{2,})/g)) if (!lettersAreStandIns(m[1]!)) return 'an e-mail domain';
  for (const m of v.matchAll(/(?<![\d.])(\d{1,3})(?:\.\d{1,3}){3}(?![\d.])/g)) if (!['0', '10', '240'].includes(m[1]!)) return 'an IPv4 address';
  // Every value of 3 or more characters is a stand-in: past the URL schemes and DID methods the recorder keeps,
  // no letter comes from outside the reduced alphabet.
  if (!lettersAreStandIns(v.replace(/(?<![A-Za-z0-9])(?:https?|wss?|at)(?=:\/\/)|(?<![A-Za-z0-9])did:(?:plc|web):/g, ''))) return 'a letter outside the stand-in alphabet';
  return null;
}

/** A transport that answers each request with the recorded answer of the same request. */
function replay(f: Fixture): { transport: Transport; asked: unknown[] } {
  const byRequest = new Map<string, Exchange>();
  for (const x of f.exchanges) byRequest.set(stableStringify(x.request), x);
  const asked: unknown[] = [];
  const transport = (async (op: OpName, request: unknown) => {
    asked.push(request);
    const x = byRequest.get(stableStringify(request));
    if (!x) throw new Error(`${f.name}: no recorded answer for ${JSON.stringify(request).slice(0, 300)}`);
    // As the client hands answers on: `stats` series resolved by name.
    return pageShape(op, structuredClone(x.answer));
  }) as Transport;
  return { transport, asked };
}

const idleClock: Clock = { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} };
const settle = async () => {
  for (let i = 0; i < 20; i++) await new Promise<void>((r) => setTimeout(r, 0));
};

async function runAll<O extends PartOp, Acc>(f: Fixture, spec: PartSpec<O, Acc>, target?: number) {
  const { transport, asked } = replay(f);
  const runner = new PartsRunner(spec, { transport, clock: idleClock, budgetMs: Number.POSITIVE_INFINITY });
  runner.ask(f.exchanges[0]!.request as Requests[O], target ? { target } : {});
  await settle();
  const snap = runner.getSnapshot();
  runner.dispose();
  return { snap, asked };
}

describe('the request layer over recorded answers', () => {
  it('walks a stats question with the plugin\'s `next` unchanged, and its buckets add up by slot', async () => {
    const f = fixture('stats-timeline-service');
    const { snap, asked } = await runAll(f, statsSpec);
    expect(asked).toEqual(f.exchanges.map((x) => x.request));
    expect(snap.state).toEqual({ kind: 'complete' });
    const answers = f.exchanges.map((x) => x.answer as StatsAnswer);
    let recorded = 0;
    for (const a of answers) for (const b of a.timeline!.buckets) recorded += b.count;
    const merged = snap.data!.timeline!.buckets;
    let total = 0;
    for (const b of merged) {
      total += b.count;
      // One service per record: the series, the uncounted and the unlisted make the bucket's count.
      let parts = (b.uncounted ?? 0) + (b.unlisted ?? 0);
      for (const [, n] of b.by ?? []) parts += n;
      expect(parts).toBe(b.count);
    }
    expect(total).toBe(recorded);
    // A slot that two calls share arrives in two pieces and is merged into one bucket of a minute.
    const req = f.exchanges[0]!.request as StatsRequest;
    for (const b of merged) expect((b.start - req.timeline!.origin) % 60 === 0 || b.start === req.query.after).toBe(true);
    expect(new Set(merged.map((b) => b.start)).size).toBe(merged.length);
  });

  it('merges a walk by series name: each answer names its own series, and a bucket counts the same in both forms', async () => {
    const f = fixture('stats-series-walk');
    expect(f.exchanges.length).toBeGreaterThan(1);
    const { snap } = await runAll(f, statsSpec);
    // By name over every part, as recorded (positions resolved per answer).
    const want = new Map<string, number>();
    for (const x of f.exchanges) {
      const tl = (x.answer as StatsWireAnswer).timeline!;
      for (const b of tl.buckets) for (const [i, n] of b.by!) want.set(String(tl.series![i]), (want.get(String(tl.series![i])) ?? 0) + n);
    }
    const got = new Map<string, number>();
    for (const b of snap.data!.timeline!.buckets) for (const [v, n] of b.by!) got.set(String(v), (got.get(String(v)) ?? 0) + n);
    expect(got).toEqual(want);
  });

  it('carries the cut marks of values as texts, and they never name a value the plugin listed whole', async () => {
    const f = fixture('stats-values-cut');
    const raw = (f.exchanges[0]!.answer as StatsWireAnswer).values![0] as CountedValuesWire;
    const { snap } = await runAll(f, statsSpec);
    const v = snap.data!.values[0]!;
    expect(v.countable).toBe(true);
    if (!v.countable) return;
    expect(v.cut).toEqual(raw.cut!.map((i) => raw.values[i]![0]));
    // A cut text is the first 256 bytes of longer values.
    for (const t of v.cut!) expect(new TextEncoder().encode(t).length).toBeLessThanOrEqual(256);
  });

  it('merges values of a low, a mid and a high-class field: values, no value and uncounted make the matches', async () => {
    const f = fixture('stats-values-low-mid-high');
    const { snap } = await runAll(f, statsSpec);
    // The high-class field could not be counted in some files: the walk ends incomplete, with that issue alone.
    expect(snap.state.kind).toBe('incomplete');
    expect(snap.issues.map((i) => i.kind)).toEqual(['uncounted']);
    for (const v of snap.data!.values) {
      expect(v.countable).toBe(true);
      if (!v.countable) continue;
      // The recorded values are trimmed to 20, so the sum holds only for keys that were not cut.
      if (f.trimmed?.some((t) => t.startsWith(`values of ${v.key}`))) continue;
      let sum = v.null + v.uncounted;
      for (const [, n] of v.values) sum += n;
      expect(sum, v.key).toBe(v.matches);
    }
    const did = snap.data!.values.find((v) => v.key === 'attributes.bluesky.did')!;
    expect(did.uncounted).toBeGreaterThan(0);
  });

  it('pages rows in page order across a continuation, without a duplicate', async () => {
    const f = fixture('rows-continuation');
    // The recorded pages are trimmed to 5 rows each: a target of 10 asks for exactly the two recorded pages.
    const { snap, asked } = await runAll(f, rowsSpec, 10);
    expect(asked).toHaveLength(2);
    const rows = snap.data!.rows;
    expect(rows).toHaveLength(10);
    expect(new Set(rows.map((r) => r.id)).size).toBe(rows.length);
    for (let i = 1; i < rows.length; i++) expect(parseNanos(rows[i - 1]!.t) >= parseNanos(rows[i]!.t)).toBe(true);
  });

  it('completes values and field names from recorded parts', async () => {
    const f = fixture('suggest-key');
    const s = await runAll(f, suggestSpec);
    const recorded = f.exchanges.flatMap((x) => (x.answer as { values: string[] }).values);
    expect(s.snap.data!.items.map((v) => v.value).sort()).toEqual([...recorded].sort());
    const n = await runAll(fixture('fields-term'), fieldsSpec);
    expect(n.snap.state).toEqual({ kind: 'complete' });
    expect(n.snap.data!.fields.every((x) => x.key.includes('bgp'))).toBe(true);
  });

  it('the coordinator sends one request for a timeline and a field and merges the recorded parts', async () => {
    const f = fixture('stats-condition-complete');
    const { transport, asked } = replay(f);
    const first = f.exchanges[0]!.request as StatsRequest;
    const c = new StatsCoordinator({ transport, clock: idleClock, publishOutcome: false, pageNow: () => 0 });
    c.register({ timeline: first.timeline! });
    c.register({ values: first.values![0]!.key });
    c.setQuery(first.query);
    await settle();
    expect(asked).toEqual(f.exchanges.map((x) => x.request));
    const values = c.view<{ countable: boolean; matches: number }>({ values: first.values![0]!.key });
    expect(values.state).toEqual({ kind: 'complete' });
    let matches = 0;
    for (const x of f.exchanges) matches += ((x.answer as StatsAnswer).values![0] as { matches: number }).matches;
    expect(values.data!.matches).toBe(matches);
  });
});

describe('the request layer over answers recorded while records arrived (write-ahead files)', () => {
  it('pages the newest rows across a continuation within one second, without a duplicate', async () => {
    const f = fixture('live-rows-head');
    const { snap, asked } = await runAll(f, rowsSpec, 10);
    expect(asked).toEqual(f.exchanges.map((x) => x.request));
    const rows = snap.data!.rows;
    expect(rows).toHaveLength(10);
    expect(new Set(rows.map((r) => r.id)).size).toBe(rows.length);
    for (let i = 1; i < rows.length; i++) expect(parseNanos(rows[i - 1]!.t) >= parseNanos(rows[i]!.t)).toBe(true);
    // Both parts stay inside the newest second, which is not whole yet: their `covered` may be empty (it was
    // for both, as recorded at about 3,000 records a second).
    expect(snap.coveredFraction).toBeGreaterThanOrEqual(0);
    expect(snap.coveredFraction).toBeLessThanOrEqual(1);
    expect(snap.issues).toEqual([]);
  });

  it('merges the head count of the last minutes by slot, every record counted once', async () => {
    const f = fixture('live-stats-head');
    const { snap } = await runAll(f, statsSpec);
    expect(snap.state).toEqual({ kind: 'complete' });
    let recorded = 0;
    for (const x of f.exchanges) for (const b of (x.answer as StatsAnswer).timeline!.buckets) recorded += b.count;
    let total = 0;
    for (const b of snap.data!.timeline!.buckets) total += b.count;
    expect(total).toBe(recorded);
    const starts = snap.data!.timeline!.buckets.map((b) => b.start);
    expect(new Set(starts).size).toBe(starts.length);
  });

  it('reads a record of a write-ahead file', async () => {
    const f = fixture('live-record-wal');
    const result = await readRecord(replay(f).transport, f.exchanges[0]!.request as Requests['record']);
    expect(result.kind).toBe('found');
  });
});

describe('the client over recorded refusals', () => {
  it('reads every 400 as a refusal with its code, and the agent\'s own body as its text', async () => {
    const f = fixture('refusals');
    const seen: string[] = [];
    try {
      for (const x of f.exchanges) {
        configureClient({ drift: 'throw', fetch: async () => new Response(JSON.stringify(x.answer), { status: x.http }) });
        const op = (typeof x.request === 'object' && x.request !== null ? (x.request as { op: OpName }).op : 'rows') ?? 'rows';
        const failure = await callFunction(op, x.request as never).then(
          () => null,
          (e: unknown) => (e instanceof ApiError ? e.detail : null),
        );
        if (failure?.kind === 'rejected') seen.push(failure.error.code);
        else if (failure?.kind === 'http') {
          expect(failure.message).not.toMatch(/^\{/);
          seen.push(`http ${failure.status}`);
        } else throw new Error(`unexpected ${JSON.stringify(failure)}`);
      }
    } finally {
      configureClient({ drift: 'off', fetch: (...args) => globalThis.fetch(...args) });
    }
    expect(new Set(seen)).toEqual(
      new Set([
        'invalid_regex', 'repeated_condition', 'invalid_number', 'unknown_level', 'operator_not_allowed', 'invalid_id',
        'no_values', 'unknown_key', 'unknown_operator', 'empty_term', 'out_of_range', 'invalid_request', 'invalid_window',
        'condition_not_allowed', 'invalid_next', 'unknown_op', 'http 400',
      ]),
    );
  });
});

describe('the words of the refusals the query bar can cause', () => {
  it('has its own sentence for every code the real plugin gives a condition or the free text', () => {
    const neutral = refusalWords('no such code');
    for (const x of fixture('refusals').exchanges) {
      const e = (x.answer as { error?: { code: string; at?: string } }).error;
      if (!e?.at || !/^\/query\/(where|text)/.test(e.at)) continue;
      expect(refusalWords(e.code), e.code).not.toBe(neutral);
    }
  });
});
