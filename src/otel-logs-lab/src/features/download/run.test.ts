// The download's walk with a scripted transport and an in-memory sink: pages written as they arrive, the
// four ends (complete, stopped, ceiling, failed with what was written), busy answers and retries through
// the foundation's rules, issues and cut values carried to the end.

import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from '../../api/client';
import type { Clock } from '../../api/parts';
import type { Answers, BusyAnswer, Query, Row, RowsAnswer, RowsRequest } from '../../api/wire';
import { runDownload, type DownloadSpec } from './run';
import type { Ceiling, Sink } from './sinks';

const QUERY: Query = { after: 0, before: 100, where: [] };

function row(i: number, extra: Partial<Row> = {}): Row {
  return { id: `r${i}`, t: String((100 - i) * 1_000_000_000), t_source: 'record', resource: 0, scope: 0, level: 'info', body: `line ${i}`, fields: [], ...extra };
}

/** Pages of `size` rows from `total`, newest first; `next` is the index to start at. */
function page(start: number, size: number, total: number, extra: Partial<RowsAnswer['status']> = {}): RowsAnswer {
  const rows = Array.from({ length: Math.min(size, total - start) }, (_, k) => row(start + k));
  const end = start + rows.length;
  const complete = end >= total;
  return {
    rows,
    resources: [[['service.name', 'cart']]],
    scopes: [{ name: '', version: '', attributes: [] }],
    status: { complete, settled_before: 0, covered: { after: 100 - end, before: 100 - start }, ...(complete ? {} : { next: { at: end } }), ...extra },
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

const CSV: DownloadSpec = { query: QUERY, direction: 'backward', format: 'csv', columns: ['message'] };
const BIG: Ceiling = { rows: 1_000_000, bytes: 1e9 };
const start = (req: RowsRequest) => (req.next ? (req.next as { at: number }).at : 0);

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
    expect(seen.map((r) => ({ next: r.next, limit: r.limit, direction: r.direction }))).toEqual([
      { next: undefined, limit: 3, direction: 'backward' },
      { next: { at: 3 }, limit: 3, direction: 'backward' },
      { next: { at: 6 }, limit: 3, direction: 'backward' },
    ]);
    expect({ ...progress, bytes: 0 }).toEqual({
      rows: 7,
      bytes: 0,
      pages: 3,
      reached: row(6).t,
      covered: { after: 93, before: 100 },
      issues: [],
      cutValues: 0,
      waiting: null,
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
