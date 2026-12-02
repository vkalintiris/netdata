// The lines similar lines groups: the rows the list held when the view opened, and more loaded on request
// up to the list's own bound. The list stays mounted under the view, but its rows are taken once, when the
// view opens: live mode keeps adding rows to the hidden list, and a sample that moved while it is read would
// move its patterns and the place "load more" continues from. More lines continue the same walk from the last
// of them, as the list would load them scrolling on; a view opened from a link (no rows taken) walks from the
// list's end. Nothing runs at import.

import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { rowsSpec, stableStringify } from '../../api/parts';
import { useParts } from '../../api/useParts';
import type { PartState } from '../../api/parts';
import type { Query, RowsRequest } from '../../api/wire';
import { resolveRows, rowsStore, type LoadedRow } from '../../state/rows';

/** The first sample when nothing was loaded before: what the list loads first. */
export const FIRST = 200;
/** The list's bound (`MAX_ROWS` in the list, not exported): the sample never holds more. */
export const MAX_SAMPLE = 5000;
/** One request of the walk; the plugin's largest page. */
const PAGE = 500;

export type Order = 'newest' | 'oldest';

/** The question a sample answers: the query and the list's order. */
export function sampleKey(query: Query, order: Order): string {
  return stableStringify({ query, order });
}

interface Snapshot {
  key: string;
  rows: readonly LoadedRow[];
}

let snapshot: Snapshot | null = null;
let lastAsked: { key: string; n: number } | null = null;
const listeners = new Set<() => void>();

/** Keeps the rows the list holds now, for the question `key`; called when the view opens. */
export function keepListRows(key: string, rows: readonly LoadedRow[] = rowsStore().get().rows): void {
  snapshot = { key, rows };
  // A view opened afresh starts from the list's rows, not from more asked in an earlier opening.
  lastAsked = null;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const get = () => snapshot;

export interface Sample {
  /** In page order: the list's rows, then the lines loaded here. */
  rows: readonly LoadedRow[];
  /** How many of `rows` came from the list. */
  fromList: number;
  state: PartState;
  /** Loading more now. */
  loading: boolean;
  /** Every matching line of the range is in the sample. */
  all: boolean;
  /** More lines can be asked: the range has more and the bound is not reached. */
  canMore: boolean;
  /** Asks `n` more lines (capped at the bound). */
  more(n: number): void;
  stop(): void;
  continue(): void;
  retry(): void;
}

export function useSample(query: Query, order: Order): Sample {
  const key = useMemo(() => sampleKey(query, order), [query, order]);
  const kept = useSyncExternalStore(subscribe, get, get);
  const base = kept && kept.key === key ? kept.rows : null;
  // How many lines the user asked for in all; the list's rows count towards it. Kept beyond the view, so
  // that Back and Forward return to the sample as it was.
  const [asked, setAskedState] = useState<{ key: string; n: number } | null>(() => lastAsked);
  const setAsked = (a: { key: string; n: number }) => {
    lastAsked = a;
    setAskedState(a);
  };
  const wanted = asked && asked.key === key ? asked.n : base ? base.length : FIRST;
  const last = base && base.length > 0 ? base[base.length - 1]!.row.id : null;
  const walking = base === null || wanted > base.length;

  const request = useMemo<RowsRequest | null>(() => {
    if (!walking) return null;
    return {
      op: 'rows',
      query,
      limit: Math.min(PAGE, base === null ? FIRST : MAX_SAMPLE),
      direction: order === 'oldest' ? 'forward' : 'backward',
      ...(last !== null ? { anchor: { id: last } } : {}),
    };
  }, [walking, query, order, last, base]);
  const walk = useParts(rowsSpec, request);

  const extra = useMemo(() => (walk.data ? resolveRows(walk.data) : []), [walk.data]);
  const fromList = base?.length ?? 0;
  const rows = useMemo(() => (base ? (extra.length > 0 ? [...base, ...extra] : base) : extra), [base, extra]);

  const s = walk.state;
  const loading = s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null);
  // The walk asks a first page; further lines are asked with `more` until the sample holds what was asked.
  useEffect(() => {
    if (!request || loading || !walk.hasMore || s.kind === 'failed' || (s.kind === 'counting' && s.waiting !== null)) return;
    const have = fromList + (walk.data?.rows.length ?? 0);
    if (have < wanted) walk.more(Math.min(wanted, MAX_SAMPLE) - have);
  }, [request, loading, walk, s, fromList, wanted]);

  const settled = walk.state.kind === 'complete' || walk.state.kind === 'incomplete';
  // Without a walk it is not known whether the list held every line; the first "more" finds out.
  const all = request !== null && settled && !walk.hasMore;
  const room = rows.length < MAX_SAMPLE;
  return {
    rows,
    fromList,
    state: request ? walk.state : { kind: 'complete' },
    loading,
    all,
    canMore: room && !all && !loading,
    more: (n) => setAsked({ key, n: Math.min(MAX_SAMPLE, rows.length + n) }),
    stop: walk.stop,
    continue: walk.continue,
    retry: walk.retry,
  };
}
