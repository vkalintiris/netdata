// One record whole (`record`, R6) as features use it: found, gone, or unreadable, told apart by `kind`.
// The row is handed on as it arrived: a body can be megabytes, so nothing here copies or serializes it.

import { useEffect, useState } from 'react';
import { ApiError, type ApiFailure, type Transport } from './client';
import { callOutcomes } from './calls';
import { singleCall, type CallState, type Clock } from './parts';
import { useTransport, usePartsEnv } from './useParts';
import { isGone, isUnreadable, scopeOf, type Issue, type RecordRequest, type Resource, type Row, type Scope } from './wire';

export type RecordResult =
  /**
   * The row with its resource and scope; the row's `resource` and `scope` are 0. Whole, unless the record was
   * too large to answer whole (R11): then `row.cut` names the values cut, and they cannot be had whole.
   */
  | { kind: 'found'; row: Row; resource: Resource; scope: Scope }
  /** The record no longer exists (retention), or never did. */
  | { kind: 'gone' }
  /** The file exists and cannot be read now; not gone, and a retry makes sense. */
  | { kind: 'unreadable'; issues: Issue[] }
  /** Too large to answer even with every value cut (R11, `bytes` as JSON): asking again gives the same. */
  | { kind: 'too_large'; bytes: number }
  /** The call failed (after the automatic retries of transient failures). */
  | { kind: 'failed'; failure: ApiFailure; message: string };

/**
 * Asks one record. Busy answers and transient failures are retried as every single call is (`singleCall`);
 * it never rejects, except with an `aborted` `ApiError` when `signal` aborts.
 */
export async function readRecord(
  transport: Transport,
  request: RecordRequest,
  opts: { signal?: AbortSignal; clock?: Clock; random?: () => number; onState?: (s: CallState) => void } = {},
): Promise<RecordResult> {
  try {
    const a = await singleCall(transport, 'record', request, opts);
    if (isUnreadable(a)) {
      const big = a.issues.find((i) => i.kind === 'too_large');
      return big ? { kind: 'too_large', bytes: big.bytes } : { kind: 'unreadable', issues: a.issues };
    }
    if (isGone(a)) return { kind: 'gone' };
    // `scopeOf` again: a transport other than the client (a test's) hands on the wire's `null` name.
    return { kind: 'found', row: a.record, resource: a.resource, scope: scopeOf(a.scope) };
  } catch (e) {
    const failure: ApiFailure = e instanceof ApiError ? e.detail : { kind: 'unreachable', message: e instanceof Error ? e.message : String(e) };
    if (failure.kind === 'aborted') throw e instanceof ApiError ? e : new ApiError(failure);
    return { kind: 'failed', failure, message: new ApiError(failure).message };
  }
}

/** What `useRecord` gives. `retry` asks again (unreadable or failed); a record too large has none. */
export type RecordView =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'busy'; attempt: number; retryAt: number }
  | { kind: 'retrying'; failure: ApiFailure; message: string; attempt: number; retryAt: number }
  | { kind: 'found'; row: Row; resource: Resource; scope: Scope }
  | { kind: 'gone' }
  | { kind: 'unreadable'; issues: Issue[]; retry(): void }
  | { kind: 'too_large'; bytes: number }
  | { kind: 'failed'; failure: ApiFailure; message: string; retry(): void };

const IDLE: RecordView = { kind: 'idle' };
const LOADING: RecordView = { kind: 'loading' };

type Held = { id: string; attempt: number; view: RecordView };

/**
 * The record of `id` (`null` asks nothing). A new id aborts the call for the old one, whose answer is never
 * shown. While unreadable or failed, the page's "Retry everything" asks again too.
 */
export function useRecord(id: string | null, tenant?: string): RecordView {
  const transport = useTransport();
  const { clock } = usePartsEnv();
  const [attempt, setAttempt] = useState(0);
  const [held, setHeld] = useState<Held | null>(null);
  const key = id === null ? null : `${tenant ?? ''}\u0000${id}`;

  useEffect(() => {
    if (id === null || key === null) return;
    const ctrl = new AbortController();
    const request: RecordRequest = { op: 'record', id, ...(tenant !== undefined ? { tenant } : {}) };
    const onState = (s: CallState) =>
      setHeld({ id: key, attempt, view: s.kind === 'busy' ? s : { kind: 'retrying', failure: s.failure, message: new ApiError(s.failure).message, attempt: s.attempt, retryAt: s.retryAt } });
    readRecord(transport, request, { signal: ctrl.signal, onState, ...(clock ? { clock } : {}) }).then(
      (r) => {
        const view: RecordView = r.kind === 'unreadable' || r.kind === 'failed' ? { ...r, retry: () => setAttempt((n) => n + 1) } : r;
        setHeld({ id: key, attempt, view });
      },
      () => {
        // Only an abort rejects: a newer id or attempt took over.
      },
    );
    return () => ctrl.abort();
  }, [transport, clock, id, tenant, key, attempt]);

  const stuck = !!key && held?.id === key && held.attempt === attempt && (held.view.kind === 'failed' || held.view.kind === 'unreadable');
  useEffect(() => (stuck ? callOutcomes().onRetry(() => setAttempt((n) => n + 1)) : undefined), [stuck]);

  if (key === null) return IDLE;
  if (!held || held.id !== key || held.attempt !== attempt) return LOADING;
  return held.view;
}
