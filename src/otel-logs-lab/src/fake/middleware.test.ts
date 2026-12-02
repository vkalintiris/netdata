// The fake served over real HTTP and read by the page's client: headers, delays and every failure kind.

import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { ApiError, callFunction, configureClient, type ApiFailure } from '../api/client';
import { FAKE_HEADERS } from './headers';
import { fakeMiddleware } from './middleware';

const NOW = Date.UTC(2026, 10, 30, 12, 0, 0);
const NOW_S = NOW / 1000;
let server: Server;
let base = '';

beforeAll(async () => {
  const mw = fakeMiddleware();
  server = createServer((req, res) => {
    void mw(req, res, (e) => {
      res.statusCode = e ? 500 : 404;
      res.end();
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  configureClient({ fetch: (url, init) => globalThis.fetch(`${base}${String(url)}`, init), drift: 'throw' });
});

afterAll(async () => {
  configureClient({ fetch: (...a) => globalThis.fetch(...a), drift: 'off' });
  await new Promise((r) => server.close(r));
});

const headers = (scenario: string, fail?: string) => ({
  [FAKE_HEADERS.now]: String(NOW),
  [FAKE_HEADERS.scenario]: scenario,
  ...(fail ? { [FAKE_HEADERS.fail]: fail } : {}),
});

const fieldsReq = { op: 'fields' as const, after: NOW_S - 3600, before: NOW_S, limit: 5 };

async function failureOf(scenario: string, fail?: string): Promise<ApiFailure> {
  try {
    await callFunction('fields', fieldsReq, { headers: headers(scenario, fail) });
  } catch (e) {
    if (e instanceof ApiError) return e.detail;
    throw e;
  }
  throw new Error('expected a failure');
}

describe('the fake over HTTP', () => {
  it('answers through the client, valid against the wire', async () => {
    const a = await callFunction('fields', fieldsReq, { headers: headers('small') });
    expect('fields' in a && a.fields).toHaveLength(5);
  });

  it('answers busy twice, then the answer', async () => {
    const h = { headers: headers('busy') };
    const body = { ...fieldsReq, limit: 4 };
    expect((await callFunction('fields', body, h)).status).toEqual({ busy: true, retry_after_ms: 200 });
    expect((await callFunction('fields', body, h)).status).toMatchObject({ busy: true });
    expect(await callFunction('fields', body, h)).toHaveProperty('fields');
  });

  it('takes a second per call in the slow scenario', async () => {
    const t = Date.now();
    await callFunction('fields', fieldsReq, { headers: headers('slow') });
    expect(Date.now() - t).toBeGreaterThanOrEqual(950);
  });

  const failures: Record<string, ApiFailure['kind']> = {
    http500: 'http',
    unreachable: 'unreachable',
    unauthorized: 'unauthorized',
    forbidden: 'unauthorized',
    timeout: 'timeout',
    not_json: 'not_json',
    bad_request: 'rejected',
  };
  for (const [fail, kind] of Object.entries(failures))
    it(`fails as ${fail}`, async () => expect((await failureOf('failing', fail)).kind).toBe(kind));

  it('counts the requests it receives, first requests apart from continuations', async () => {
    await globalThis.fetch(`${base}/__fake/counts?reset=1`);
    await callFunction('fields', fieldsReq, { headers: headers('small') });
    await callFunction('fields', { ...fieldsReq, next: { edge: 1 } } as typeof fieldsReq, { headers: headers('small') }).catch(() => {});
    expect(await (await globalThis.fetch(`${base}/__fake/counts`)).json()).toEqual({ fields: { first: 1, continued: 1, aborted: 0 } });
  });

  it('answers 404 for another Function and leaves other paths alone', async () => {
    expect((await globalThis.fetch(`${base}/api/v3/function?function=other`, { method: 'POST', body: '{}' })).status).toBe(404);
    expect((await globalThis.fetch(`${base}/index.html`)).status).toBe(404);
  });

  it('survives a call aborted while it waits, and counts it as aborted', async () => {
    await globalThis.fetch(`${base}/__fake/counts?reset=1`);
    const ctrl = new AbortController();
    const p = callFunction('fields', fieldsReq, { headers: headers('slow'), signal: ctrl.signal });
    setTimeout(() => ctrl.abort(), 100);
    await expect(p).rejects.toMatchObject({ detail: { kind: 'aborted' } });
    expect(await callFunction('fields', fieldsReq, { headers: headers('small') })).toHaveProperty('fields');
    // The aborted call's wait ends within the slow scenario's second.
    await new Promise((r) => setTimeout(r, 1000));
    expect(await (await globalThis.fetch(`${base}/__fake/counts`)).json()).toEqual({ fields: { first: 2, continued: 0, aborted: 1 } });
  });
});
