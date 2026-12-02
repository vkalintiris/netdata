// The newest record this node holds, over all time: what an empty range offers to go to, and whether the node
// ever received logs at all. One `rows` question of limit 1, newest first, from 1 s to just after now; on the
// plugin it reads the newest files first and stops at the first row (about 40 ms over 2,000 files).

import { rowsSpec } from '../api/parts';
import { useParts } from '../api/useParts';
import type { NanosText, RowsRequest } from '../api/wire';
import { useQuery } from './query';
import { useAddressState } from './store';

/** `found`: the newest record's time; `never`: no record and nothing failed; else not known. */
export type Newest = { state: 'unknown' } | { state: 'failed' } | { state: 'never' } | { state: 'found'; t: NanosText };

/** The request: all time, no conditions, one row. `nowS` is the page's clock when the question was resolved. */
export function newestRequest(nowS: number, windowBefore: number, tenant?: string): RowsRequest {
  // Records written after the question was resolved are not asked for: the request stays the same from one
  // render to the next.
  const before = Math.max(windowBefore, nowS + 1);
  return { op: 'rows', query: { after: 1, before, where: [], ...(tenant !== undefined ? { tenant } : {}) }, limit: 1, direction: 'backward' };
}

/**
 * The newest record over all time, asked only while `active` (the empty state asks it when the range holds no
 * logs). An answer with no row but with issues is not taken as proof that the node never received logs.
 */
export function useNewestRecord(active: boolean): Newest {
  const { window, resolvedAt } = useAddressState();
  const tenant = useQuery().tenant;
  const view = useParts(rowsSpec, active ? newestRequest(Math.floor(resolvedAt / 1000), window.before, tenant) : null);
  if (!active) return { state: 'unknown' };
  const row = view.data?.rows[0];
  if (row) return { state: 'found', t: row.t };
  if (view.state.kind === 'failed') return { state: 'failed' };
  if (view.state.kind === 'complete') return view.issues.length > 0 ? { state: 'failed' } : { state: 'never' };
  // Stopped before a row (by the user, or issues on an incomplete walk): nothing is concluded.
  if (view.state.kind === 'incomplete') return { state: 'failed' };
  return { state: 'unknown' };
}
