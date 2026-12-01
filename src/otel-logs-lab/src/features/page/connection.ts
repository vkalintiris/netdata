// The connection to the agent, once for the page (design 3.9): every call's outcome is reported here, and
// the page shows one message for what concerns the agent as a whole instead of one per part. Two kinds of
// trouble are kept apart:
//
// - reach: the agent cannot be reached, refuses the token, times out (504), or answers 502/503. Any answer
//   from the agent (a refusal or a 500 included) clears it, because the agent was reached.
// - understanding, per operation: an answer that is not JSON, or does not match the wire. Only a good answer
//   of the same operation clears it, so that one drifting operation is not hidden by the others.
//
// The foundation's client gives no page-wide view of outcomes yet; `fetchFeed.ts` feeds this meanwhile, and a
// later change in `src/api/client.ts` can call `report` instead.

import type { ApiFailure } from '../../api/client';
import type { OpName } from '../../api/wire';

/** One call's outcome: `failure` null when an answer the page understands arrived (busy included). */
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

const OK: ConnectionState = { reach: null, understanding: [] };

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

/** The pure transition, for tests and for the monitor. */
export function next(state: ConnectionState, r: CallReport, at: number): ConnectionState {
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

/** One sentence per trouble, written for the person reading the page. */
export function troubleWords(f: ApiFailure): { title: string; hint: string } {
  switch (f.kind) {
    case 'unreachable':
      return { title: 'The agent cannot be reached.', hint: 'Check that the Netdata Agent runs and that this page can reach it.' };
    case 'unauthorized':
      return f.token === 'missing'
        ? { title: `The agent refused the request (HTTP ${f.status}): no token is configured.`, hint: 'Give the page a token for this agent.' }
        : { title: `The agent refused the token (HTTP ${f.status}).`, hint: 'The token may be wrong or expired. Give the page a new token.' };
    case 'timeout':
      return { title: 'The agent timed out waiting for the plugin (HTTP 504).', hint: 'The plugin may be overloaded or stopped.' };
    case 'http':
      return { title: `The agent answered HTTP ${f.status}.`, hint: 'The agent may be restarting.' };
    case 'not_json':
      return { title: 'The agent answered with something that is not JSON.', hint: 'Something between the page and the agent may answer instead of it.' };
    case 'drift':
      return {
        title: 'The answers are not what this page understands.',
        hint: `The plugin and the page may be of different versions. ${f.problems.slice(0, 2).join('; ')}`,
      };
    case 'rejected':
    case 'aborted':
      return { title: 'The request failed.', hint: '' };
  }
}

export class ConnectionMonitor {
  private state: ConnectionState = OK;
  private listeners = new Set<() => void>();
  private retryListeners = new Set<() => void>();

  constructor(private readonly now: () => number = () => Date.now()) {}

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): ConnectionState => this.state;

  report(r: CallReport): void {
    const s = next(this.state, r, this.now());
    if (s === this.state) return;
    this.state = s;
    for (const l of [...this.listeners]) l();
  }

  /** Parts that can re-ask by themselves listen here; the page's Retry calls `retryAll`. */
  onRetry(l: () => void): () => void {
    this.retryListeners.add(l);
    return () => this.retryListeners.delete(l);
  }

  retryAll(): void {
    for (const l of [...this.retryListeners]) l();
  }
}

let monitor: ConnectionMonitor | null = null;

export function connectionMonitor(): ConnectionMonitor {
  monitor ??= new ConnectionMonitor();
  return monitor;
}
