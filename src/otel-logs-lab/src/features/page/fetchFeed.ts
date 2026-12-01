// Meanwhile feeder of the connection monitor: it watches the page's calls to the `otel-logs` Function at the
// browser's `fetch` and classifies each outcome as `src/api/client.ts` does. It hands the response on
// untouched and reads a clone; anything it fails at is ignored. When the client reports outcomes itself,
// this file goes away.

import type { ApiFailure } from '../../api/client';
import { validateAnswer } from '../../api/validate';
import { OP_NAMES, type OpName } from '../../api/wire';
import type { CallReport } from './connection';

export function isFunctionCall(url: string): boolean {
  return url.includes('/api/v3/function') && url.includes('function=otel-logs');
}

function urlOf(input: RequestInfo | URL): string {
  if (typeof input === 'string') return input;
  if (input instanceof URL) return input.href;
  return input.url;
}

function opOf(body: unknown): OpName | null {
  if (typeof body !== 'string') return null;
  try {
    const op = (JSON.parse(body) as { op?: unknown }).op;
    return typeof op === 'string' && (OP_NAMES as readonly string[]).includes(op) ? (op as OpName) : null;
  } catch {
    return null;
  }
}

/** The outcome of one answer, as the client would type it; `null` for an answer the page understands. */
export async function failureOf(response: Response, op: OpName | null): Promise<ApiFailure | null> {
  const status = response.status;
  if (response.headers.get('x-lab-proxy') === 'unreachable') return { kind: 'unreachable', message: '' };
  if (status === 401 || status === 403) {
    const token = response.headers.get('x-lab-token');
    return { kind: 'unauthorized', status, token: token === 'sent' || token === 'missing' ? token : 'unknown' };
  }
  if (status === 504) return { kind: 'timeout' };
  if (status === 400) return { kind: 'rejected', error: { code: '', message: '', at: '' } };
  if (!response.ok) return { kind: 'http', status, message: '' };
  let body: unknown;
  try {
    body = JSON.parse(await response.text());
  } catch {
    return { kind: 'not_json', message: '' };
  }
  if (op === null) return null;
  const problems = validateAnswer(op, body);
  return problems.length > 0 ? { kind: 'drift', problems } : null;
}

/** Wraps `target.fetch`; returns the undoing. */
export function installFetchFeed(feed: (r: CallReport) => void, target: { fetch: typeof fetch } = globalThis): () => void {
  const original = target.fetch;
  const wrapped: typeof fetch = (input, init) => {
    // Called on the global object: a browser refuses `fetch` called as a method of anything else.
    const p = original.call(globalThis, input, init);
    let url: string;
    try {
      url = urlOf(input);
    } catch {
      return p;
    }
    if (!isFunctionCall(url)) return p;
    const op = opOf(init?.body);
    // Attached before the caller's own handlers, so the clone is taken before the body is read.
    p.then(
      (res) => {
        let copy: Response;
        try {
          copy = res.clone();
        } catch {
          return;
        }
        failureOf(copy, op).then(
          (failure) => feed({ op, failure }),
          () => {},
        );
      },
      (e: unknown) => {
        if (init?.signal?.aborted) return;
        feed({ op, failure: { kind: 'unreachable', message: e instanceof Error ? e.message : String(e) } });
      },
    );
    return p;
  };
  target.fetch = wrapped;
  return () => {
    if (target.fetch === wrapped) target.fetch = original;
  };
}
