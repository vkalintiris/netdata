import { afterEach, describe, expect, it } from 'vitest';
import { ApiError, callFunction, configureClient, type ApiFailure } from './client';

function respond(status: number, body: string, headers: Record<string, string> = {}): typeof fetch {
  return async () => new Response(body, { status, headers });
}

async function failureOf(f: typeof fetch): Promise<ApiFailure> {
  configureClient({ fetch: f, drift: 'throw' });
  try {
    await callFunction('fields', { op: 'fields', after: 0, before: 1, limit: 1 });
  } catch (e) {
    if (e instanceof ApiError) return e.detail;
    throw e;
  }
  throw new Error('expected a failure');
}

afterEach(() => configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' }));

describe('the client maps failures to types', () => {
  const cases: Record<string, [typeof fetch, ApiFailure]> = {
    'transport error': [async () => Promise.reject(new TypeError('fetch failed')), { kind: 'unreachable', message: 'fetch failed' }],
    'the dev server cannot reach the agent': [respond(502, 'cannot reach', { 'x-lab-proxy': 'unreachable' }), { kind: 'unreachable', message: 'cannot reach' }],
    'no token': [respond(401, '', { 'x-lab-token': 'missing' }), { kind: 'unauthorized', status: 401, token: 'missing' }],
    'token refused': [respond(403, '', { 'x-lab-token': 'sent' }), { kind: 'unauthorized', status: 403, token: 'sent' }],
    "the agent's timeout": [respond(504, 'x'), { kind: 'timeout' }],
    'a refusal with the structured body': [
      respond(400, JSON.stringify({ error: { code: 'invalid', message: 'bad key', at: '/query/where/0/key' } })),
      { kind: 'rejected', error: { code: 'invalid', message: 'bad key', at: '/query/where/0/key' } },
    ],
    'a 400 without it': [respond(400, 'bad'), { kind: 'http', status: 400, message: 'bad' }],
    'not JSON': [respond(200, '<html>'), { kind: 'not_json', message: '<html>' }],
    drift: [
      respond(200, JSON.stringify({ fields: [], status: { complete: true } })),
      {
        kind: 'drift',
        problems: [
          '.services: missing',
          '.matched: missing',
          '.truncated: missing',
          '.status.covered: missing',
          '.status.remaining: missing',
          '.status.took_ms: missing',
          '.status.settled_before: missing',
          '.status.searched: missing',
          '.status.issues: missing',
        ],
      },
    ],
    "the bridge's handler error (R3: a 500 with the error's text)": [
      respond(500, JSON.stringify({ error: 'function handler error: otel-logs: the `rows` operation is not implemented yet; the request is valid', status: 500 })),
      { kind: 'http', status: 500, message: 'function handler error: otel-logs: the `rows` operation is not implemented yet; the request is valid' },
    ],
    'a refusal of the body as a whole, without `at`': [
      respond(400, JSON.stringify({ error: { code: 'invalid_request', message: 'the body must be a JSON object' } })),
      { kind: 'rejected', error: { code: 'invalid_request', message: 'the body must be a JSON object' } },
    ],
  };
  for (const [name, [f, want]] of Object.entries(cases)) it(name, async () => expect(await failureOf(f)).toEqual(want));

  it('posts to the Function with the timeout in the URL, and answers busy as data', async () => {
    let seen: [string, RequestInit | undefined] | null = null;
    configureClient({
      drift: 'throw',
      fetch: async (url, init) => {
        seen = [String(url), init];
        return new Response(JSON.stringify({ status: { busy: true, retry_after_ms: 100 } }), { status: 200 });
      },
    });
    const a = await callFunction('suggest', { op: 'suggest', after: 0, before: 1, key: 'k', term: '', limit: 5 }, { timeoutSeconds: 3, headers: { 'x-a': '1' } });
    expect(a).toEqual({ status: { busy: true, retry_after_ms: 100 } });
    expect(seen![0]).toBe('/api/v3/function?function=otel-logs&timeout=3');
    expect(seen![1]!.method).toBe('POST');
    expect((seen![1]!.headers as Record<string, string>)['x-a']).toBe('1');
  });
});
