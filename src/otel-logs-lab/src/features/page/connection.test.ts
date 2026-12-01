import { describe, expect, it } from 'vitest';
import type { ApiFailure } from '../../api/client';
import { handle } from '../../fake/plugin';
import { ConnectionMonitor, next, type CallReport, type ConnectionState } from './connection';
import { installFetchFeed } from './fetchFeed';

const OK: ConnectionState = { reach: null, understanding: [] };
const unreachable: ApiFailure = { kind: 'unreachable', message: 'x' };
const drift: ApiFailure = { kind: 'drift', problems: ['/rows: missing'] };

function run(reports: [CallReport, number][]): ConnectionState {
  return reports.reduce((s, [r, at]) => next(s, r, at), OK);
}

describe('the connection: one state for the page', () => {
  it('counts calls of one kind since the first, and starts again on another kind', () => {
    expect(
      run([
        [{ op: 'rows', failure: unreachable }, 1],
        [{ op: 'stats', failure: unreachable }, 2],
        [{ op: 'fields', failure: { kind: 'unauthorized', status: 401, token: 'sent' } }, 3],
      ]),
    ).toEqual({ reach: { failure: { kind: 'unauthorized', status: 401, token: 'sent' }, since: 3, last: 3, calls: 1 }, understanding: [] });
    expect(run([[{ op: 'rows', failure: unreachable }, 1], [{ op: 'stats', failure: unreachable }, 5]]).reach).toEqual({ failure: unreachable, since: 1, last: 5, calls: 2 });
  });

  it('clears when any answer arrives, a refusal or a 500 included; an abort changes nothing', () => {
    const down = run([[{ op: 'rows', failure: { kind: 'timeout' } }, 1]]);
    expect(next(down, { op: 'rows', failure: { kind: 'aborted' } }, 2)).toBe(down);
    expect(next(down, { op: 'rows', failure: null }, 2)).toEqual(OK);
    expect(next(down, { op: 'stats', failure: { kind: 'rejected', error: { code: 'x', message: 'y', at: '' } } }, 2)).toEqual(OK);
    expect(next(down, { op: 'stats', failure: { kind: 'http', status: 500, message: '' } }, 2)).toEqual(OK);
    expect(next(down, { op: 'stats', failure: { kind: 'http', status: 503, message: '' } }, 2).reach?.calls).toBe(1);
    expect(next(OK, { op: 'rows', failure: null }, 1)).toBe(OK);
  });

  it('keeps a drifting operation until that operation answers well', () => {
    const s = run([
      [{ op: 'fields', failure: drift }, 1],
      [{ op: 'rows', failure: null }, 2],
      [{ op: 'fields', failure: drift }, 3],
    ]);
    expect(s).toEqual({ reach: null, understanding: [{ op: 'fields', failure: drift, since: 1, last: 3, calls: 2 }] });
    expect(next(s, { op: 'fields', failure: null }, 4)).toEqual(OK);
  });

  it('tells its listeners only of changes, and asks the retry listeners on retryAll', () => {
    const m = new ConnectionMonitor(() => 7);
    let told = 0;
    let retried = 0;
    m.subscribe(() => told++);
    m.onRetry(() => retried++);
    m.report({ op: 'rows', failure: null });
    m.report({ op: 'rows', failure: unreachable });
    m.report({ op: 'rows', failure: null });
    m.retryAll();
    expect([told, retried, m.get()]).toEqual([2, 1, OK]);
  });
});

describe('the fetch watcher that feeds it meanwhile', () => {
  const URL = '/api/v3/function?function=otel-logs&timeout=10';

  function setup(reply: (body: unknown) => Response | Promise<Response>) {
    const reports: CallReport[] = [];
    const target = { fetch: (async (_u: RequestInfo | URL, init?: RequestInit) => reply(JSON.parse(String(init?.body)))) as typeof fetch };
    const original = target.fetch;
    const undo = installFetchFeed((r) => reports.push(r), target);
    return { reports, target, undo, original };
  }

  const settle = () => new Promise((r) => setTimeout(r, 5));

  it('classifies each outcome as the client does, and leaves the answer readable', async () => {
    const answers: [number, string, Record<string, string>][] = [
      [200, handle({ op: 'fields', after: 0, before: 10, limit: 1 }, { scenario: 'small', seed: 1, nowMs: 5000 }).body, {}],
      [200, '<html>', {}],
      [200, '{"fields":[]}', {}],
      [401, 'no', { 'x-lab-token': 'missing' }],
      [502, '', { 'x-lab-proxy': 'unreachable' }],
      [504, 'timeout', {}],
      [503, 'starting', {}],
    ];
    let i = 0;
    const { reports, target } = setup(() => {
      const [status, body, headers] = answers[i++]!;
      return new Response(body, { status, headers });
    });
    const read: string[] = [];
    for (let n = 0; n < answers.length; n++) read.push(await (await target.fetch(URL, { method: 'POST', body: '{"op":"fields"}' })).text());
    await settle();
    expect(read).toEqual(answers.map((a) => a[1]));
    expect(reports.map((r) => [r.op, r.failure?.kind ?? null])).toEqual([
      ['fields', null],
      ['fields', 'not_json'],
      ['fields', 'drift'],
      ['fields', 'unauthorized'],
      ['fields', 'unreachable'],
      ['fields', 'timeout'],
      ['fields', 'http'],
    ]);
    expect(reports[3]!.failure).toEqual({ kind: 'unauthorized', status: 401, token: 'missing' });
  });

  it('reports a network failure, but not an abort; ignores other addresses; undoes itself', async () => {
    const ctrl = new AbortController();
    const { reports, target, undo, original } = setup(() => {
      throw new TypeError('Failed to fetch');
    });
    await expect(target.fetch(URL, { method: 'POST', body: '{"op":"rows"}' })).rejects.toThrow('Failed to fetch');
    ctrl.abort();
    await expect(target.fetch(URL, { method: 'POST', body: '{"op":"rows"}', signal: ctrl.signal })).rejects.toThrow();
    await expect(target.fetch('/elsewhere', { method: 'POST', body: '{"op":"rows"}' })).rejects.toThrow();
    await settle();
    expect(reports).toEqual([{ op: 'rows', failure: { kind: 'unreachable', message: 'Failed to fetch' } }]);
    undo();
    expect(target.fetch).toBe(original);
  });
});
