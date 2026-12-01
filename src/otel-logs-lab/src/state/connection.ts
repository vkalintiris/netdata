// The page-wide view of every call's outcome (`src/api/calls.ts`), for React.

import { useSyncExternalStore } from 'react';
import { callOutcomes, type ConnectionState } from '../api/calls';

export { callOutcomes, isTroubled, type CallReport, type ConnectionState, type Trouble } from '../api/calls';

/** The connection's troubles now: reach (the agent as a whole) and understanding per operation. */
export function useConnection(): ConnectionState {
  const s = callOutcomes();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}

/** Re-asks every failed question and call. */
export function retryAll(): void {
  callOutcomes().retryAll();
}
