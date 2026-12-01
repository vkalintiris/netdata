// The React face of `parts.ts`: one runner per component, re-asked when the question's key changes.

import { createContext, createElement, useContext, useEffect, useEffectEvent, useMemo, useState, useSyncExternalStore, type ReactNode } from 'react';
import { httpTransport, type Transport } from './client';
import { PartsRunner, SettledCache, questionKey, singleCall, stableStringify, type CallState, type Clock, type PartOp, type PartSpec, type PartsSnapshot } from './parts';
import { ApiError, type ApiFailure } from './client';
import { callOutcomes } from './calls';
import type { Answers, OpName, Requests } from './wire';

export interface PartsEnv {
  transport: Transport;
  cache: SettledCache;
  clock?: Clock;
}

const defaultEnv: PartsEnv = { transport: httpTransport, cache: new SettledCache() };

const PartsEnvContext = createContext<PartsEnv>(defaultEnv);

/** Overrides the transport or cache below it (tests, or a page that wants its own cache). */
export function PartsEnvProvider({ env, children }: { env: Partial<PartsEnv>; children: ReactNode }) {
  const parent = useContext(PartsEnvContext);
  const value = useMemo(() => ({ ...parent, ...env }), [parent, env]);
  return createElement(PartsEnvContext.Provider, { value }, children);
}

/** The page's transport, cache and clock (the stats coordinator builds its runners with them). */
export function usePartsEnv(): PartsEnv {
  return useContext(PartsEnvContext);
}

/** The transport of the page, for single calls (`record`) that do not go through a runner. */
export function useTransport(): Transport {
  return useContext(PartsEnvContext).transport;
}

function pendingSnapshot<Acc>(raw: PartsSnapshot<Acc>, key: string | null): PartsSnapshot<Acc> {
  return {
    ...raw,
    key,
    state: key === null ? { kind: 'idle' } : { kind: 'loading' },
    data: null,
    window: null,
    covered: null,
    coveredFraction: 0,
    remaining: null,
    estimateMs: null,
    usedMs: 0,
    parts: 0,
    cachedParts: 0,
    issues: [],
    searched: [],
    settledBefore: null,
    hasMore: false,
  };
}

export interface PartsView<Acc> extends PartsSnapshot<Acc> {
  stop(): void;
  continue(): void;
  retry(): void;
  /** Rows: load `n` more (a page by default). */
  more(n?: number): void;
  /**
   * Hands the current question's data over and keeps `rest(data)` in its place (rows: `take(forgetRows)`
   * after each part, so that the caller keeps its own bounded window and the runner one part). It does not
   * notify: call it from an effect or a subscription; the next snapshot shows what is kept. `useParts` always
   * sets it; it is optional only so that views a feature builds by hand still type-check.
   */
  take?(rest: (acc: Acc) => Acc): { key: string; data: Acc } | null;
}

/**
 * Asks `request` and returns what has arrived so far. `null` asks nothing. A request with the same key
 * as the current one keeps the current answer; any other aborts it.
 */
export function useParts<O extends PartOp, Acc>(
  spec: PartSpec<O, Acc>,
  request: Requests[O] | null,
  options: { target?: number } = {},
): PartsView<Acc> {
  const env = useContext(PartsEnvContext);
  const [runner] = useState(
    () => new PartsRunner(spec, { transport: env.transport, cache: env.cache, ...(env.clock ? { clock: env.clock } : {}) }),
  );
  const key = request ? questionKey(spec.op, request) : null;
  const target = options.target;
  // Runs with the latest request, but only when the question's key changes.
  const askCurrent = useEffectEvent(() => {
    if (request) runner.ask(request, target === undefined ? {} : { target });
    else runner.clear();
  });

  useEffect(() => {
    askCurrent();
  }, [runner, key]);

  // Clears rather than ends the runner, so that a remount (React's strict mode) can ask again.
  useEffect(() => () => runner.dispose(), [runner]);

  const raw = useSyncExternalStore(runner.subscribe, runner.getSnapshot, runner.getSnapshot);
  // Between a change of question and the effect that asks it, the runner still holds the old one.
  const snap = raw.key === key ? raw : pendingSnapshot(raw, key);
  return useMemo(
    () => ({
      ...snap,
      stop: () => runner.stop(),
      continue: () => runner.continue(),
      retry: () => runner.retry(),
      more: (n?: number) => runner.more(n),
      take: (rest: (acc: Acc) => Acc) => runner.take(rest),
    }),
    [snap, runner],
  );
}

/** The state of a single call (`record`), for the page. */
export type SingleCallView<T> =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'busy'; attempt: number; retryAt: number }
  | { kind: 'retrying'; failure: ApiFailure; message: string; attempt: number; retryAt: number }
  | { kind: 'failed'; failure: ApiFailure; message: string; retry(): void }
  | { kind: 'done'; data: T };

type Settled<T> = { key: string; attempt: number; view: SingleCallView<T> };

/**
 * One call that is not a question in parts, such as `record`: busy and transient failures are retried as
 * the runner does (`singleCall`); a new request aborts the old one; `null` asks nothing.
 */
export function useSingleCall<Op extends OpName>(op: Op, request: Requests[Op] | null): SingleCallView<Answers[Op]> {
  const env = useContext(PartsEnvContext);
  const key = request ? `${op}:${stableStringify(request)}` : null;
  const [attempt, setAttempt] = useState(0);
  const [settled, setSettled] = useState<Settled<Answers[Op]> | null>(null);
  const latest = useEffectEvent(() => request);

  useEffect(() => {
    const req = latest();
    if (!key || !req) return;
    const ctrl = new AbortController();
    const onState = (s: CallState) => {
      const view: SingleCallView<Answers[Op]> =
        s.kind === 'busy' ? s : { kind: 'retrying', failure: s.failure, message: new ApiError(s.failure).message, attempt: s.attempt, retryAt: s.retryAt };
      setSettled({ key, attempt, view });
    };
    singleCall(env.transport, op, req, { signal: ctrl.signal, onState, ...(env.clock ? { clock: env.clock } : {}) }).then(
      (data) => setSettled({ key, attempt, view: { kind: 'done', data } }),
      (e: unknown) => {
        if (ctrl.signal.aborted) return;
        const failure: ApiFailure = e instanceof ApiError ? e.detail : { kind: 'unreachable', message: String(e) };
        setSettled({ key, attempt, view: { kind: 'failed', failure, message: new ApiError(failure).message, retry: () => setAttempt((n) => n + 1) } });
      },
    );
    return () => ctrl.abort();
  }, [env, op, key, attempt]);

  // While failed, the page's "Retry everything" retries this call too.
  const failed = !!key && settled?.key === key && settled.attempt === attempt && settled.view.kind === 'failed';
  useEffect(() => (failed ? callOutcomes().onRetry(() => setAttempt((n) => n + 1)) : undefined), [failed]);

  if (!key) return { kind: 'idle' };
  // An answer to another request, or to an earlier attempt, is never shown.
  if (!settled || settled.key !== key || settled.attempt !== attempt) return { kind: 'loading' };
  return settled.view;
}
