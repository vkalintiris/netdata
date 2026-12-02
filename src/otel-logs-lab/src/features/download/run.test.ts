// The download's walk with a scripted transport and an in-memory sink: pages written as they arrive, the
// four ends (complete, stopped, ceiling, failed with what was written), busy answers and retries through
// the foundation's rules, issues and cut values carried to the end.

import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from '../../api/client';
import type { Clock } from '../../api/parts';
import type { Answers, BusyAnswer, Query, Row, RowsAnswer, RowsRequest } from '../../api/wire';
import { emptyProgress, runDownload, timeLeft, type DownloadSpec } from './run';
import type { Ceiling, Sink } from './sinks';

const QUERY: Query = { after: 0, before: 100, where: [] };

function row(i: number, extra: Partial<Row> = {}): Row {
  return { id: `r${i}`, t: String((100 - i) * 1_000_000_000), t_source: 'record', resource: 0, scope: 0, level: 'info', body: `line ${i}`, fields: [], ...extra };
}

/**
 * Pages of `size` rows from `total`, newest first. `next` is opaque to the page, as the plugin's is
 * (`{ v, … }`); only this scripted plugin reads its own token, through `start`.
 */
function page(start: number, size: number, total: number, extra: Partial<RowsAnswer['status']> = {}): RowsAnswer {
  const rows = Array.from({ length: Math.min(size, total - start) }, (_, k) => row(start + k));
  const end = start + rows.length;
  const complete = end >= total;
  return {
    rows,
    resources: [[['service.name', 'cart']]],
    scopes: [{ name: '', version: '', attributes: [] }],
    status: { complete, settled_before: 0, covered: { after: 100 - end, before: 100 - start }, ...(complete ? {} : { next: { v: 1, token: `p${end}` } }), ...extra },
  };
}

type Script = (req: RowsRequest, call: number) => RowsAnswer | BusyAnswer | ApiError;

function transport(script: Script, seen: RowsRequest[] = []): Transport {
  return (async (_op: string, req: RowsRequest, signal: AbortSignal) => {
    seen.push(req);
    await Promise.resolve();
    if (signal.aborted) throw new ApiError({ kind: 'aborted' });
    const a = script(req, seen.length);
    if (a instanceof ApiError) throw a;
    return a as Answers['rows'];
  }) as unknown as Transport;
}

/** Retries wait no time. */
const clock: Clock = { now: () => 0, setTimeout: (fn) => setTimeout(fn, 0), clearTimeout: (h) => clearTimeout(h as number) };

function memory(): Sink & { text(): string; closed: boolean; writes: number } {
  const chunks: Uint8Array[] = [];
  const s = {
    kind: 'memory' as const,
    name: 'x',
    closed: false,
    writes: 0,
    write: async (b: Uint8Array) => {
      chunks.push(b);
      s.writes++;
    },
    close: async () => {
      s.closed = true;
    },
    text: () => new TextDecoder().decode(new Uint8Array(chunks.flatMap((c) => [...c]))),
  };
  return s;
}

const CSV: DownloadSpec = { query: QUERY, direction: 'backward', format: 'csv', columns: ['message'], exact: false, total: null };
const BIG: Ceiling = { rows: 1_000_000, bytes: 1e9 };
/** The scripted plugin reads its own continuation token. */
const start = (req: RowsRequest) => (req.next ? Number((req.next as unknown as { token: string }).token.slice(1)) : 0);

describe('runDownload', () => {
  it('walks every page, writes each as it arrives, and ends complete', async () => {
    const sink = memory();
    const seen: RowsRequest[] = [];
    const { end, progress } = await runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 7), seen),
      sink,
      ceiling: BIG,
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
    });
    expect(end).toEqual({ kind: 'complete' });
    expect(sink.text()).toBe(['message', ...Array.from({ length: 7 }, (_, i) => `line ${i}`)].join('\r\n') + '\r\n');
    expect(sink.writes).toBe(4);
    expect(sink.closed).toBe(true);
    // A continuation is the same request plus the answer's `next`, as it came.
    const first = seen[0]!;
    expect(first.next).toBeUndefined();
    expect(seen.slice(1)).toEqual([
      { ...first, next: { v: 1, token: 'p3' } },
      { ...first, next: { v: 1, token: 'p6' } },
    ]);
    expect(first).toEqual({ op: 'rows', query: QUERY, limit: 3, direction: 'backward', max_bytes: 4 * 1024 * 1024 });
    expect({ ...progress, bytes: 0 }).toEqual({
      rows: 7,
      bytes: 0,
      pages: 3,
      reached: row(6).t,
      covered: { after: 93, before: 100 },
      issues: [],
      cutValues: 0,
      waiting: null,
      activeMs: 0,
    });
    expect(progress.bytes).toBe(new TextEncoder().encode(sink.text()).length);
  });

  it('stops at the rows ceiling inside a page and says so', async () => {
    const sink = memory();
    const { end, progress } = await runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 10)),
      sink,
      ceiling: { rows: 5, bytes: 1e9 },
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
    });
    expect(end).toEqual({ kind: 'ceiling', which: 'rows' });
    expect(progress.rows).toBe(5);
    expect(sink.text().trim().split('\r\n')).toHaveLength(6);
  });

  it('stops after the rows asked, which is not a partial file; a count above the ceiling stops at the ceiling', async () => {
    const sink = memory();
    const seen: RowsRequest[] = [];
    const asked = await runDownload({ ...CSV, rows: 4 }, { transport: transport((req) => page(start(req), 3, 10), seen), sink, ceiling: BIG, signal: new AbortController().signal, pageRows: 3, clock });
    expect([asked.end, asked.progress.rows, seen.length]).toEqual([{ kind: 'count' }, 4, 2]);
    expect(sink.text().trim().split('\r\n')).toHaveLength(5);
    const over = await runDownload({ ...CSV, rows: 9 }, { transport: transport((req) => page(start(req), 3, 10)), sink: memory(), ceiling: { rows: 5, bytes: 1e9 }, signal: new AbortController().signal, pageRows: 3, clock });
    expect(over.end).toEqual({ kind: 'ceiling', which: 'rows' });
    // Fewer records than asked: complete.
    const few = await runDownload({ ...CSV, rows: 50 }, { transport: transport((req) => page(start(req), 3, 7)), sink: memory(), ceiling: BIG, signal: new AbortController().signal, pageRows: 3, clock });
    expect(few.end).toEqual({ kind: 'complete' });
  });

  it('a ceiling met by the window’s last row is complete', async () => {
    const { end } = await runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 6)),
      sink: memory(),
      ceiling: { rows: 6, bytes: 1e9 },
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
    });
    expect(end).toEqual({ kind: 'complete' });
  });

  it('stops before the row that would pass the bytes ceiling', async () => {
    const sink = memory();
    // "message\r\n" is 9 bytes, each "line N\r\n" 8.
    const { end, progress } = await runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 10)),
      sink,
      ceiling: { rows: 100, bytes: 9 + 8 * 4 + 3 },
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
    });
    expect(end).toEqual({ kind: 'ceiling', which: 'bytes' });
    expect(progress.rows).toBe(4);
    expect(progress.bytes).toBe(41);
  });

  it('stopped by the user: keeps what was written and closes the file', async () => {
    const sink = memory();
    const ctrl = new AbortController();
    const { end, progress } = await runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 10)),
      sink,
      ceiling: BIG,
      signal: ctrl.signal,
      pageRows: 3,
      clock,
      onProgress: (p) => p.pages === 1 && ctrl.abort(),
    });
    expect(end).toEqual({ kind: 'stopped' });
    expect(progress.rows).toBe(3);
    expect(sink.closed).toBe(true);
  });

  it('stopped while a page is in flight: the page is dropped, the file closed', async () => {
    const sink = memory();
    const ctrl = new AbortController();
    let calls = 0;
    const t = (async (_op: string, req: RowsRequest) => {
      calls++;
      if (calls === 1) return page(start(req), 3, 10);
      ctrl.abort();
      throw new ApiError({ kind: 'aborted' });
    }) as unknown as Transport;
    const { end, progress } = await runDownload(CSV, { transport: t, sink, ceiling: BIG, signal: ctrl.signal, pageRows: 3, clock });
    expect(end).toEqual({ kind: 'stopped' });
    expect(progress.rows).toBe(3);
    expect(sink.closed).toBe(true);
  });

  it('a failure after some pages ends failed, with what was written', async () => {
    const sink = memory();
    const { end, progress } = await runDownload(CSV, {
      transport: transport((req, call) => (call === 1 ? page(start(req), 3, 10) : new ApiError({ kind: 'rejected', error: { code: 'invalid_next', message: 'next is not a continuation' } }))),
      sink,
      ceiling: BIG,
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
    });
    expect(end).toEqual({ kind: 'failed', message: 'next is not a continuation' });
    expect(progress.rows).toBe(3);
    expect(sink.closed).toBe(true);
  });

  it('a transient failure is retried by the foundation’s rules, up to its cap', async () => {
    const states: string[] = [];
    let failures = 0;
    const { end } = await runDownload(CSV, {
      transport: transport((req) => {
        if (start(req) === 3 && failures < 2) {
          failures++;
          return new ApiError({ kind: 'http', status: 500, message: 'boom' });
        }
        return page(start(req), 3, 6);
      }),
      sink: memory(),
      ceiling: BIG,
      signal: new AbortController().signal,
      pageRows: 3,
      clock,
      random: () => 0,
      onProgress: (p) => p.waiting && states.push(p.waiting.kind),
    });
    expect(end).toEqual({ kind: 'complete' });
    expect(states).toEqual(['retrying', 'retrying']);

    const forever = await runDownload(CSV, {
      transport: transport(() => new ApiError({ kind: 'unreachable', message: 'x' })),
      sink: memory(),
      ceiling: BIG,
      signal: new AbortController().signal,
      clock,
      random: () => 0,
    });
    expect(forever.end).toEqual({ kind: 'failed', message: 'The agent cannot be reached.' });
  });

  it('waits on a busy plugin and says so', async () => {
    const states: string[] = [];
    let busy = 0;
    const { end } = await runDownload(CSV, {
      transport: transport((req) => (busy++ < 2 ? { status: { busy: true, retry_after_ms: 1 } } : page(start(req), 3, 3))),
      sink: memory(),
      ceiling: BIG,
      signal: new AbortController().signal,
      clock,
      random: () => 0,
      onProgress: (p) => p.waiting && states.push(`${p.waiting.kind} ${p.waiting.attempt}`),
    });
    expect(end).toEqual({ kind: 'complete' });
    expect(states).toEqual(['busy 1', 'busy 2']);
  });

  it('carries issues and cut values to the end', async () => {
    const { progress } = await runDownload(CSV, {
      transport: transport((req) => {
        const a = page(start(req), 2, 4, { issues: [{ kind: 'source_failed', files: 1 }] });
        a.rows[0] = { ...a.rows[0]!, cut: [['body', 40000]] };
        return a;
      }),
      sink: memory(),
      ceiling: BIG,
      signal: new AbortController().signal,
      pageRows: 2,
      clock,
    });
    expect(progress.issues).toEqual([{ kind: 'source_failed', files: 2 }]);
    expect(progress.cutValues).toBe(2);
  });

  it('a write that fails ends failed and asks no more pages', async () => {
    const seen: RowsRequest[] = [];
    const sink = memory();
    sink.write = async () => {
      throw new Error('disk full');
    };
    const { end } = await runDownload(
      { ...CSV, format: 'ndjson' },
      { transport: transport((req) => page(start(req), 3, 10), seen), sink, ceiling: BIG, signal: new AbortController().signal, pageRows: 3, clock },
    );
    expect(end).toEqual({ kind: 'failed', message: 'Writing the file failed: disk full' });
    expect(seen).toHaveLength(1);
  });
});

describe('the CSV apostrophe and the switch for exact values', () => {
  const formula = (req: RowsRequest) => {
    const a = page(start(req), 3, 3);
    a.rows[0]!.body = '=HYPERLINK("x")';
    a.rows[1]!.body = '-5';
    a.rows[2]!.body = '@user, hi';
    return a;
  };
  const cases: Record<string, [exact: boolean, want: string]> = {
    'by default a leading apostrophe': [false, 'message\r\n"\'=HYPERLINK(""x"")"\r\n\'-5\r\n"\'@user, hi"\r\n'],
    'exact values as sent': [true, 'message\r\n"=HYPERLINK(""x"")"\r\n-5\r\n"@user, hi"\r\n'],
  };
  for (const [name, [exact, want]] of Object.entries(cases))
    it(name, async () => {
      const sink = memory();
      await runDownload({ ...CSV, exact }, { transport: transport(formula), sink, ceiling: BIG, signal: new AbortController().signal, pageRows: 3, clock });
      expect(sink.text()).toBe(want);
    });
});

describe('pause', () => {
  it('holds the walk between pages; the time paused is not counted', async () => {
    let t = 0;
    const timed: Clock = { now: () => t, setTimeout: (fn) => setTimeout(fn, 0), clearTimeout: (h) => clearTimeout(h as number) };
    let release: () => void = () => {};
    let held: Promise<void> | null = null;
    const seen: RowsRequest[] = [];
    const progress: number[] = [];
    const run = runDownload(CSV, {
      transport: transport((req) => {
        t += 100;
        return page(start(req), 3, 6);
      }, seen),
      sink: memory(),
      ceiling: BIG,
      signal: new AbortController().signal,
      pageRows: 3,
      clock: timed,
      gate: () => held ?? Promise.resolve(),
      onProgress: (p) => {
        if (p.pages === 1 && !held) held = new Promise((r) => (release = r));
        progress.push(p.activeMs);
      },
    });
    await new Promise((r) => setTimeout(r, 5));
    expect(seen).toHaveLength(1);
    t += 60_000;
    release();
    const { end, progress: last } = await run;
    expect(end).toEqual({ kind: 'complete' });
    expect(seen).toHaveLength(2);
    expect(last.activeMs).toBe(200);
  });

  it('stopped while paused: ends stopped, the file closed', async () => {
    const ctrl = new AbortController();
    const sink = memory();
    const run = runDownload(CSV, {
      transport: transport((req) => page(start(req), 3, 6)),
      sink,
      ceiling: BIG,
      signal: ctrl.signal,
      pageRows: 3,
      clock,
      gate: () => new Promise(() => {}),
    });
    await new Promise((r) => setTimeout(r, 5));
    ctrl.abort();
    expect((await run).end).toEqual({ kind: 'stopped' });
    expect(sink.closed).toBe(true);
  });
});

describe('timeLeft', () => {
  const p = (over: Partial<ReturnType<typeof emptyProgress>>) => ({ ...emptyProgress(), ...over });
  const spec = { query: QUERY, total: null };
  const cases: Record<string, [ReturnType<typeof timeLeft>, ReturnType<typeof timeLeft> | null]> = {
    'nothing before two pages': [timeLeft(p({ pages: 1, rows: 500, activeMs: 1000 }), { ...spec, total: 2000 }, BIG), null],
    'rows left at the rate so far when the count is known': [timeLeft(p({ pages: 2, rows: 1000, bytes: 1000, activeMs: 2000 }), { ...spec, total: 3000 }, BIG), { ms: 4000, rough: false, stopsAt: null }],
    'the row ceiling when it is lower than the count': [
      timeLeft(p({ pages: 2, rows: 1000, bytes: 1000, activeMs: 2000 }), { ...spec, total: 3000 }, { rows: 2000, bytes: 1e9 }),
      { ms: 2000, rough: false, stopsAt: { which: 'rows', rows: 2000 } },
    ],
    // 2,300 bytes a row: 1 GB holds 434,782 rows, fewer than the 1,000,000 of the row ceiling.
    'the byte ceiling when it comes first, from the bytes per row': [
      timeLeft(p({ pages: 2, rows: 1000, bytes: 2_300_000, activeMs: 1000 }), { ...spec, total: 2_000_000 }, { rows: 1_000_000, bytes: 1e9 }),
      { ms: 433_782, rough: false, stopsAt: { which: 'bytes', rows: 434_782 } },
    ],
    'no ceiling when the records end first': [timeLeft(p({ pages: 2, rows: 1000, bytes: 2_300_000, activeMs: 1000 }), { ...spec, total: 3000 }, { rows: 1_000_000, bytes: 1e9 }), { ms: 2000, rough: false, stopsAt: null }],
    'else the range still to walk, rough': [timeLeft(p({ pages: 2, rows: 10, bytes: 100, activeMs: 1000, covered: { after: 75, before: 100 } }), spec, BIG), { ms: 3000, rough: true, stopsAt: null }],
    'a ceiling judged from the range walked': [
      timeLeft(p({ pages: 2, rows: 10, bytes: 100, activeMs: 1000, covered: { after: 75, before: 100 } }), spec, { rows: 20, bytes: 1e9 }),
      { ms: 1000, rough: true, stopsAt: { which: 'rows', rows: 20 } },
    ],
    'nothing written yet: the range still to walk': [timeLeft(p({ pages: 2, rows: 0, activeMs: 1000, covered: { after: 75, before: 100 } }), spec, BIG), { ms: 3000, rough: true, stopsAt: null }],
    'nothing known': [timeLeft(p({ pages: 2, rows: 10, activeMs: 1000 }), spec, BIG), null],
  };
  for (const [name, [got, want]] of Object.entries(cases)) it(name, () => expect(got).toEqual(want));
});
