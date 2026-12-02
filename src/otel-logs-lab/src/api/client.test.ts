import { afterEach, describe, expect, it } from 'vitest';
import { ApiError, answerSource, callFunction, configureClient, describeFailure, isTransient, statusOf, type ApiFailure } from './client';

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
      { kind: 'http', status: 500, message: 'function handler error: otel-logs: the `rows` operation is not implemented yet; the request is valid', handler: true },
    ],
    // The real agent (L3a): 412 alike without a token and with one it does not accept.
    "the agent's 412 without a token": [
      respond(412, JSON.stringify({ status: 412, errorMessage: 'You need to be authenticated' }), { 'x-lab-token': 'missing' }),
      { kind: 'unauthorized', status: 412, token: 'missing' },
    ],
    "the agent's 412 with a token it does not accept": [
      respond(412, JSON.stringify({ status: 412, errorMessage: 'You need to be authenticated' }), { 'x-lab-token': 'sent' }),
      { kind: 'unauthorized', status: 412, token: 'sent' },
    ],
    "a body the bridge cannot read: the agent's error shape, its text alone": [
      respond(400, JSON.stringify({ status: 400, errorMessage: 'Invalid request: invalid type: null, expected struct OtelLogsRequest' })),
      { kind: 'http', status: 400, message: 'Invalid request: invalid type: null, expected struct OtelLogsRequest' },
    ],
    "the agent's own 503 is not the plugin's error": [
      respond(503, JSON.stringify({ status: 503, errorMessage: 'starting' })),
      { kind: 'http', status: 503, message: 'starting' },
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

describe('which failures retry by themselves', () => {
  it('retries what can pass, and not the plugin\'s own error', () => {
    expect(isTransient({ kind: 'http', status: 500, message: 'x' })).toBe(true);
    expect(isTransient({ kind: 'http', status: 503, message: 'starting' })).toBe(true);
    expect(isTransient({ kind: 'timeout' })).toBe(true);
    expect(isTransient({ kind: 'http', status: 500, message: 'function handler error: x', handler: true })).toBe(false);
    expect(isTransient({ kind: 'unauthorized', status: 412, token: 'sent' })).toBe(false);
  });
});

describe('who answered', () => {
  it('tells the fake from an agent by the dev server\'s marks, failures included', async () => {
    await failureOf(respond(412, '{}', { 'x-lab-token': 'sent' }));
    expect(answerSource()).toBe('agent');
    await failureOf(respond(500, 'x', { 'x-lab-fake': '1' }));
    expect(answerSource()).toBe('fake');
    // An answer without either mark changes nothing.
    await failureOf(respond(500, 'x'));
    expect(answerSource()).toBe('fake');
  });
});

describe('the words of a failure', () => {
  it('say no status code: the banner words, with the code apart for an info mark', () => {
    const cases: Record<string, [ApiFailure, string, number | null]> = {
      'no token': [{ kind: 'unauthorized', status: 412, token: 'missing' }, 'The agent asks for a token, and this page has none.', 412],
      'a refused token': [{ kind: 'unauthorized', status: 412, token: 'sent' }, 'The agent did not accept the token of this page: it may have expired.', 412],
      'sign in': [{ kind: 'unauthorized', status: 401, token: 'unknown' }, 'The agent asks you to sign in.', 401],
      timeout: [{ kind: 'timeout' }, 'The agent timed out waiting for the plugin.', 504],
      'an error with a text': [{ kind: 'http', status: 503, message: 'restarting' }, 'The agent answered with an error: restarting.', 503],
      "the plugin's own error": [{ kind: 'http', status: 500, message: 'no such file', handler: true }, 'The plugin could not answer: no such file.', 500],
      unreachable: [{ kind: 'unreachable', message: 'x' }, 'The agent cannot be reached.', null],
    };
    for (const [name, [f, words, status]] of Object.entries(cases)) {
      expect(describeFailure(f), name).toBe(words);
      expect(describeFailure(f), name).not.toMatch(/HTTP|\d{3}/);
      expect(statusOf(f), name).toBe(status);
    }
  });
});
