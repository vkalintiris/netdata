// One function per operation of the `otel-logs` Function. Every failure becomes an `ApiError`
// with a typed `detail`, so that the page can tell a user's mistake from a broken connection.

import { callOutcomes } from './calls';
import { validateAnswer, validateErrorBody } from './validate';
import { scopeOf, type Answers, type BusyAnswer, type ErrorBody, type OpName, type Requests, type ScopeWire } from './wire';

export type ApiFailure =
  /** The agent (or the dev server's forward to it) cannot be reached. */
  | { kind: 'unreachable'; message: string }
  /** 401 or 403; `token` says whether the dev server had a token to send. */
  | { kind: 'unauthorized'; status: number; token: 'sent' | 'missing' | 'unknown' }
  /** 504: the agent's own timeout. */
  | { kind: 'timeout' }
  /** 400 with the plugin's structured body: the request was not understood. */
  | { kind: 'rejected'; error: ErrorBody['error'] }
  /** Any other HTTP failure. */
  | { kind: 'http'; status: number; message: string }
  /** A 200 whose body is not JSON. */
  | { kind: 'not_json'; message: string }
  /** The answer does not match `wire.ts`. Only raised where drift checks are fatal (tests). */
  | { kind: 'drift'; problems: string[] }
  | { kind: 'aborted' };

export class ApiError extends Error {
  readonly detail: ApiFailure;
  constructor(detail: ApiFailure) {
    super(describeFailure(detail));
    this.name = 'ApiError';
    this.detail = detail;
  }
}

/** One sentence for the page. */
export function describeFailure(f: ApiFailure): string {
  switch (f.kind) {
    case 'unreachable':
      return 'The agent cannot be reached.';
    case 'unauthorized':
      return f.token === 'missing'
        ? `The agent refused the request (HTTP ${f.status}): no token is configured.`
        : `The agent refused the token (HTTP ${f.status}).`;
    case 'timeout':
      return 'The agent timed out waiting for the plugin (HTTP 504).';
    case 'rejected':
      return f.error.at ? `${f.error.message} (at ${f.error.at})` : f.error.message;
    case 'http':
      return `The agent answered HTTP ${f.status}${f.message ? `: ${f.message}` : ''}.`;
    case 'not_json':
      return 'The agent answered with something that is not JSON.';
    case 'drift':
      return `The answer does not match the wire: ${f.problems.slice(0, 3).join('; ')}`;
    case 'aborted':
      return 'The request was aborted.';
  }
}

/** Failures worth retrying by themselves with growing delays. */
export function isTransient(f: ApiFailure): boolean {
  return f.kind === 'unreachable' || f.kind === 'timeout' || (f.kind === 'http' && f.status >= 500);
}

export interface CallOptions {
  signal?: AbortSignal;
  /** The only timeout the Agent reads is the URL's. */
  timeoutSeconds?: number;
  /** Extra headers for this call (the fake plugin's scenario). */
  headers?: Record<string, string>;
}

/** How a drift between an answer and `wire.ts` is handled. */
export type DriftMode = 'off' | 'warn' | 'throw';

interface ClientConfig {
  headers: Record<string, string>;
  drift: DriftMode;
  fetch: typeof fetch;
}

const config: ClientConfig = {
  headers: {},
  drift: import.meta.env?.DEV ? 'warn' : 'off',
  fetch: (...args) => globalThis.fetch(...args),
};

/** Extra headers (the fake plugin's scenario), the drift mode, or a fetch for tests. */
export function configureClient(c: Partial<ClientConfig>): void {
  Object.assign(config, c);
}

const DEFAULT_TIMEOUT: Record<OpName, number> = { rows: 10, stats: 10, fields: 10, suggest: 5, record: 10 };

/**
 * Raw call: the parsed answer, busy answers included. Every outcome is reported to `callOutcomes()`; in
 * development an answer that does not match `wire.ts` is reported as drift and still returned.
 */
export async function callFunction<O extends OpName>(
  op: O,
  request: Requests[O],
  opts: CallOptions = {},
): Promise<Answers[O] | BusyAnswer> {
  try {
    const { body, drift } = await callOnce(op, request, opts);
    // A drifting answer still reached the agent.
    callOutcomes().report({ op, failure: null });
    if (drift) callOutcomes().report({ op, failure: drift });
    return body;
  } catch (e) {
    callOutcomes().report({ op, failure: e instanceof ApiError ? e.detail : { kind: 'unreachable', message: String(e) } });
    throw e;
  }
}

async function callOnce<O extends OpName>(
  op: O,
  request: Requests[O],
  opts: CallOptions,
): Promise<{ body: Answers[O] | BusyAnswer; drift: ApiFailure | null }> {
  const timeout = opts.timeoutSeconds ?? DEFAULT_TIMEOUT[op];
  const url = `/api/v3/function?function=otel-logs&timeout=${encodeURIComponent(String(timeout))}`;
  let response: Response;
  try {
    response = await config.fetch(url, {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...config.headers, ...opts.headers },
      body: JSON.stringify(request),
      signal: opts.signal,
    });
  } catch (e) {
    if (opts.signal?.aborted) throw new ApiError({ kind: 'aborted' });
    throw new ApiError({ kind: 'unreachable', message: e instanceof Error ? e.message : String(e) });
  }

  let text: string;
  try {
    text = await response.text();
  } catch (e) {
    if (opts.signal?.aborted) throw new ApiError({ kind: 'aborted' });
    throw new ApiError({ kind: 'unreachable', message: e instanceof Error ? e.message : String(e) });
  }

  if (!response.ok) throw new ApiError(failureOf(response, text));

  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    throw new ApiError({ kind: 'not_json', message: text.slice(0, 200) });
  }

  let drift: ApiFailure | null = null;
  if (config.drift !== 'off') {
    const problems = validateAnswer(op, body);
    if (problems.length > 0) {
      if (config.drift === 'throw') throw new ApiError({ kind: 'drift', problems });
      console.error(`otel-logs ${op}: the answer does not match wire.ts`, problems);
      drift = { kind: 'drift', problems };
    }
  }
  return { body: pageShape(op, body) as Answers[O] | BusyAnswer, drift };
}

/** The wire's `null` scope name or version becomes `''`, the page's form (`scopeOf`), in one place. */
function pageShape(op: OpName, body: unknown): unknown {
  if (typeof body !== 'object' || body === null) return body;
  const b = body as { scopes?: unknown; scope?: unknown };
  if (op === 'rows' && Array.isArray(b.scopes)) return { ...b, scopes: b.scopes.map((s) => scopeOf(s as ScopeWire)) };
  if (op === 'record' && typeof b.scope === 'object' && b.scope !== null) return { ...b, scope: scopeOf(b.scope as ScopeWire) };
  return body;
}

function failureOf(response: Response, text: string): ApiFailure {
  const status = response.status;
  // The dev server marks failures of its own forward, so that they are not taken for the agent's.
  if (response.headers.get('x-lab-proxy') === 'unreachable') return { kind: 'unreachable', message: text.slice(0, 200) };
  if (status === 401 || status === 403) {
    const token = response.headers.get('x-lab-token');
    return { kind: 'unauthorized', status, token: token === 'sent' || token === 'missing' ? token : 'unknown' };
  }
  if (status === 504) return { kind: 'timeout' };
  if (status === 400) {
    try {
      const body: unknown = JSON.parse(text);
      if (validateErrorBody(body).length === 0) return { kind: 'rejected', error: (body as ErrorBody).error };
    } catch {
      // Not the structured body: reported as a plain HTTP failure below.
    }
  }
  return { kind: 'http', status, message: errorText(text).slice(0, 200) };
}

/** The bridge answers a handler error with `{"error": "<text>", "status": <code>}`: its text alone. */
function errorText(text: string): string {
  try {
    const body: unknown = JSON.parse(text);
    if (typeof body === 'object' && body !== null && typeof (body as { error?: unknown }).error === 'string') return (body as { error: string }).error;
  } catch {
    // Not JSON: the text as it came.
  }
  return text;
}

export const rows = (r: Requests['rows'], o?: CallOptions) => callFunction('rows', r, o);
export const stats = (r: Requests['stats'], o?: CallOptions) => callFunction('stats', r, o);
export const fields = (r: Requests['fields'], o?: CallOptions) => callFunction('fields', r, o);
export const suggest = (r: Requests['suggest'], o?: CallOptions) => callFunction('suggest', r, o);
export const record = (r: Requests['record'], o?: CallOptions) => callFunction('record', r, o);

/** What `parts.ts` needs from the network; tests pass a scripted one. */
export type Transport = <O extends OpName>(op: O, request: Requests[O], signal: AbortSignal) => Promise<Answers[O] | BusyAnswer>;

export const httpTransport: Transport = (op, request, signal) => callFunction(op, request, { signal });

/** A transport that adds headers to every call. */
export function transportWith(headers: Record<string, string>): Transport {
  return (op, request, signal) => callFunction(op, request, { signal, headers });
}
