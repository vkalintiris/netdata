// Serves the fake plugin from the Vite development server (Node only).
// The page chooses a scenario with headers that `api/client.ts` sends; see `FAKE_HEADERS`.

import type { IncomingMessage, ServerResponse } from 'node:http';
import { FAIL_KINDS, SCENARIOS, handle, truth, type FailKind, type FakeContext, type Scenario, type StatsBody } from './plugin';
import { BadRequest } from './match';
import { FAKE_HEADERS } from './headers';

export { FAKE_HEADERS };

export function contextOf(req: IncomingMessage): FakeContext {
  const header = (name: string) => {
    const v = req.headers[name];
    return Array.isArray(v) ? v[0] : v;
  };
  const scenario = header(FAKE_HEADERS.scenario);
  const fail = header(FAKE_HEADERS.fail);
  const seed = Number(header(FAKE_HEADERS.seed));
  const now = Number(header(FAKE_HEADERS.now));
  const ctx: FakeContext = {
    scenario: (SCENARIOS as readonly string[]).includes(scenario ?? '') ? (scenario as Scenario) : 'default',
    seed: Number.isInteger(seed) ? seed : 1,
    nowMs: Number.isFinite(now) && now > 0 ? now : Date.now(),
  };
  if ((FAIL_KINDS as readonly string[]).includes(fail ?? '')) ctx.fail = fail as FailKind;
  return ctx;
}

async function readBody(req: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks).toString('utf8');
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

type Next = (err?: unknown) => void;

/**
 * Requests the fake received, per operation: first requests of a question apart from continuations, and
 * those the page aborted before the answer.
 */
const counts: Record<string, { first: number; continued: number; aborted: number }> = {};

function countOf(body: unknown): { first: number; continued: number; aborted: number } | null {
  if (typeof body !== 'object' || body === null) return null;
  return (counts[String((body as { op?: unknown }).op)] ??= { first: 0, continued: 0, aborted: 0 });
}

function count(body: unknown): void {
  const c = countOf(body);
  if (!c) return;
  if ((body as { next?: unknown }).next === undefined) c.first++;
  else c.continued++;
}

/** Connect middleware: `/api/v3/function?function=otel-logs` and the test-only `/__fake/truth`. */
export function fakeMiddleware() {
  return async (req: IncomingMessage, res: ServerResponse, next: Next) => {
    const url = new URL(req.url ?? '/', 'http://lab');
    // For the check lists: GET /__fake/counts reads the counters, ?reset=1 zeroes them.
    if (url.pathname === '/__fake/counts') {
      const out = JSON.stringify(counts);
      if (url.searchParams.get('reset') === '1') for (const k of Object.keys(counts)) delete counts[k];
      res.setHeader('content-type', 'application/json');
      return res.end(out);
    }
    const isFunction = url.pathname === '/api/v3/function';
    const isTruth = url.pathname === '/__fake/truth';
    if (!isFunction && !isTruth) return next();
    if (req.method !== 'POST') {
      res.statusCode = 405;
      return res.end('POST only');
    }
    if (isFunction && url.searchParams.get('function') !== 'otel-logs') {
      res.statusCode = 404;
      return res.end('the fake serves only the otel-logs function');
    }
    try {
      const text = await readBody(req);
      let body: unknown;
      try {
        body = JSON.parse(text);
      } catch {
        res.statusCode = 400;
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify({ error: { code: 'invalid_request', message: 'the body is not JSON' } }));
      }
      const ctx = contextOf(req);
      if (isTruth) {
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify(truth(ctx, body as StatsBody)));
      }
      count(body);
      const reply = handle(body, ctx);
      await sleep(reply.delayMs);
      // The page aborted the call meanwhile.
      if (res.destroyed) {
        const c = countOf(body);
        if (c) c.aborted++;
        return;
      }
      if (reply.drop) return req.socket.destroy();
      res.statusCode = reply.status;
      // Lets the page say that the fake answered (`answerSource` in `api/client.ts`).
      res.setHeader('x-lab-fake', '1');
      for (const [k, v] of Object.entries(reply.headers ?? {})) res.setHeader(k, v);
      res.end(reply.body);
    } catch (e) {
      if (e instanceof BadRequest) {
        res.statusCode = 400;
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify({ error: { code: e.code, message: e.message, at: e.at } }));
      }
      next(e);
    }
  };
}
