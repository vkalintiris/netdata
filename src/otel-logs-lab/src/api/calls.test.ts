import { afterEach, describe, expect, it } from 'vitest';
import { CONNECTION_OK, callOutcomes, nextConnection } from './calls';
import { callFunction, configureClient } from './client';
import { PartsRunner, statsSpec, type Clock } from './parts';
import type { Transport } from './client';
import { ApiError } from './client';

const respond = (status: number, body: string): typeof fetch => async () => new Response(body, { status });
const ok = JSON.stringify({ status: { complete: true, covered: { after: 0, before: 1 }, remaining: { files: 0, bytes: 0 }, took_ms: 1, settled_before: 0, searched: [], issues: [] }, timeline: { step: 1, origin: 0, buckets: [] } });
const req = { op: 'stats' as const, query: { after: 0, before: 1, where: [] }, timeline: { step: 1, origin: 0 } };

afterEach(() => {
  configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' });
  callOutcomes().reset();
});

describe('call outcomes, page-wide', () => {
  it('keeps reach troubles apart from understanding, with since, last and the count of calls', () => {
    let s = nextConnection(CONNECTION_OK, { op: 'rows', failure: { kind: 'unreachable', message: '' } }, 10);
    s = nextConnection(s, { op: 'stats', failure: { kind: 'unreachable', message: '' } }, 20);
    expect(s.reach).toMatchObject({ since: 10, last: 20, calls: 2 });
    s = nextConnection(s, { op: 'stats', failure: { kind: 'drift', problems: ['x'] } }, 30);
    // Any answer clears reach; only a good answer of the same operation clears its drift.
    s = nextConnection(s, { op: 'rows', failure: null }, 40);
    expect(s.reach).toBeNull();
    expect(s.understanding.map((u) => u.op)).toEqual(['stats']);
    s = nextConnection(s, { op: 'stats', failure: null }, 50);
    expect(s).toEqual(CONNECTION_OK);
    expect(nextConnection(s, { op: 'rows', failure: { kind: 'http', status: 503, message: '' } }, 60).reach?.failure.kind).toBe('http');
    expect(nextConnection(s, { op: 'rows', failure: { kind: 'aborted' } }, 60)).toBe(s);
  });

  it('every call through the client reports, and drift in development is a trouble, not a thrown error', async () => {
    configureClient({ fetch: respond(504, 'timeout'), drift: 'warn' });
    await expect(callFunction('stats', req)).rejects.toThrow();
    expect(callOutcomes().get().reach?.failure.kind).toBe('timeout');
    configureClient({ fetch: respond(200, JSON.stringify({ unexpected: 1 })) });
    const errors = console.error;
    console.error = () => {};
    try {
      await callFunction('stats', req);
    } finally {
      console.error = errors;
    }
    expect(callOutcomes().get().reach).toBeNull();
    expect(callOutcomes().get().understanding[0]).toMatchObject({ op: 'stats', failure: { kind: 'drift' } });
    configureClient({ fetch: respond(200, ok) });
    await callFunction('stats', req);
    expect(callOutcomes().get()).toEqual(CONNECTION_OK);
  });

  it('retryAll re-asks every failed question, and only failed ones', async () => {
    const clock: Clock = { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} };
    let fail = true;
    let calls = 0;
    const transport = (async () => {
      calls++;
      if (fail) throw new ApiError({ kind: 'http', status: 400, message: '' });
      return JSON.parse(ok);
    }) as unknown as Transport;
    const failed = new PartsRunner(statsSpec, { transport, clock });
    failed.ask(req);
    await new Promise((r) => setTimeout(r, 0));
    expect(failed.getSnapshot().state.kind).toBe('failed');
    fail = false;
    callOutcomes().retryAll();
    await new Promise((r) => setTimeout(r, 0));
    expect(failed.getSnapshot().state.kind).toBe('complete');
    expect(calls).toBe(2);
    callOutcomes().retryAll();
    expect(calls).toBe(2);
    failed.dispose();
  });
});
