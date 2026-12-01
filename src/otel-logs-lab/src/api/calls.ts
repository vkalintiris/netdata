// Every call's outcome, once for the page (design 3.9). `client.ts` reports each call of the `otel-logs`
// Function here, so the page shows one message for the agent as a whole instead of one per part. Two kinds
// of trouble are kept apart:
//
// - reach: the agent cannot be reached, refuses the token, times out (504), or answers 502/503. Any answer
//   from the agent (a refusal or a 500 included) clears it, because the agent was reached.
// - understanding, per operation: an answer that is not JSON, or that does not match the wire (drift, checked
//   in development only). Only a good answer of the same operation clears it, so one drifting operation is
//   not hidden by the others.
//
// `retryAll()` re-asks every failed question in parts and every failed single call.

import type { ApiFailure } from './client';
import type { OpName } from './wire';

/** One call's outcome: `failure` is `null` when an answer the page understands arrived (busy included). */
export interface CallReport {
  op: OpName | null;
  failure: ApiFailure | null;
}

export interface Trouble {
  failure: ApiFailure;
  /** Milliseconds: the first failed call of this kind, and the latest. */
  since: number;
  last: number;
  /** Failed calls of this kind since it began. */
  calls: number;
}

export interface ConnectionState {
  reach: Trouble | null;
  /** Per operation, answers that are not what the page understands. */
  understanding: readonly (Trouble & { op: OpName | null })[];
}

export const CONNECTION_OK: ConnectionState = { reach: null, understanding: [] };

type Category = 'reach' | 'understanding' | 'reached' | 'ignore';

export function categoryOf(f: ApiFailure | null): Category {
  if (f === null) return 'reached';
  switch (f.kind) {
    case 'unreachable':
    case 'unauthorized':
    case 'timeout':
      return 'reach';
    case 'http':
      // A gateway that cannot reach the agent, or an agent that is starting.
      return f.status === 502 || f.status === 503 ? 'reach' : 'reached';
    case 'not_json':
    case 'drift':
      return 'understanding';
    case 'rejected':
      return 'reached';
    case 'aborted':
      return 'ignore';
  }
}

/** Same kind of failure: the message stays and its count grows. */
function sameKind(a: ApiFailure, b: ApiFailure): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === 'unauthorized' && b.kind === 'unauthorized') return a.status === b.status && a.token === b.token;
  if (a.kind === 'http' && b.kind === 'http') return a.status === b.status;
  return true;
}

function grow(prev: Trouble | null | undefined, failure: ApiFailure, at: number): Trouble {
  if (prev && sameKind(prev.failure, failure)) return { failure, since: prev.since, last: at, calls: prev.calls + 1 };
  return { failure, since: at, last: at, calls: 1 };
}

/** The pure transition. */
export function nextConnection(state: ConnectionState, r: CallReport, at: number): ConnectionState {
  switch (categoryOf(r.failure)) {
    case 'ignore':
      return state;
    case 'reach':
      return { ...state, reach: grow(state.reach, r.failure!, at) };
    case 'understanding': {
      const prev = state.understanding.find((u) => u.op === r.op);
      const rest = state.understanding.filter((u) => u.op !== r.op);
      return { ...state, understanding: [...rest, { ...grow(prev, r.failure!, at), op: r.op }] };
    }
    case 'reached': {
      const understanding = r.failure === null ? state.understanding.filter((u) => u.op !== r.op) : state.understanding;
      if (state.reach === null && understanding.length === state.understanding.length) return state;
      return { reach: null, understanding };
    }
  }
}

export function isTroubled(s: ConnectionState): boolean {
  return s.reach !== null || s.understanding.length > 0;
}

export class CallOutcomes {
  private state: ConnectionState = CONNECTION_OK;
  private listeners = new Set<() => void>();
  private retryListeners = new Set<() => void>();

  constructor(private readonly now: () => number = () => Date.now()) {}

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): ConnectionState => this.state;

  report(r: CallReport): void {
    const s = nextConnection(this.state, r, this.now());
    if (s === this.state) return;
    this.state = s;
    for (const l of [...this.listeners]) l();
  }

  /** Failed parts and calls listen while they are failed; returns the unsubscription. */
  onRetry(l: () => void): () => void {
    this.retryListeners.add(l);
    return () => this.retryListeners.delete(l);
  }

  /** Re-asks every failed question and call now (the page's "Retry everything"). */
  retryAll(): void {
    for (const l of [...this.retryListeners]) l();
  }

  /** Forgets every trouble (tests). */
  reset(): void {
    this.state = CONNECTION_OK;
    for (const l of [...this.listeners]) l();
  }
}

let outcomes: CallOutcomes | null = null;

/** The page's one store of call outcomes. */
export function callOutcomes(): CallOutcomes {
  outcomes ??= new CallOutcomes();
  return outcomes;
}
