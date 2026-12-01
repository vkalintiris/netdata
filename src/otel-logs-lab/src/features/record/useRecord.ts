// The record the panel shows: taken from the loaded rows at once when it is there, and asked with `record`
// only when it must be: the record is not among the loaded rows (a link, the around view), or its cut
// values are wanted whole (design 3.6).

import { useCallback, useEffect, useState } from 'react';
import { ApiError } from '../../api/client';
import { useTransport } from '../../api/useParts';
import { isBusy, isGone, type RecordAnswer } from '../../api/wire';
import { useLoadedRowsSelector, type LoadedRow, type LoadedRows } from '../../state/rows';

export type Shown =
  | { kind: 'loading' }
  | { kind: 'found'; rec: LoadedRow; whole: boolean; fetchingWhole: boolean; wholeError: string | null }
  | { kind: 'gone' }
  | { kind: 'failed'; message: string }
  | { kind: 'busy'; attempt: number };

type Fetched = { id: string; answer: RecordAnswer } | { id: string; error: string } | { id: string; busy: number };

const sameRow = (a: LoadedRow | null, b: LoadedRow | null) => a?.row === b?.row && a?.resource === b?.resource;

export function useRecord(id: string, wantWhole: boolean): { shown: Shown; retry: () => void } {
  const select = useCallback((s: LoadedRows) => {
    for (const r of s.rows) if (r.row.id === id) return r;
    return null;
  }, [id]);
  const loaded = useLoadedRowsSelector(select, sameRow);

  // The list may let go of the row while it is shown; the panel keeps what it had.
  const [kept, setKept] = useState<LoadedRow | null>(null);
  if (loaded && !sameRow(kept, loaded)) setKept(loaded);
  const base = loaded ?? (kept?.row.id === id ? kept : null);

  const [fetched, setFetched] = useState<Fetched | null>(null);
  const [attempt, setAttempt] = useState(0);
  const transport = useTransport();
  const current = fetched?.id === id ? fetched : null;
  const haveWhole = current !== null && 'answer' in current;
  const needsWhole = base !== null && wantWhole && (base.row.cut?.length ?? 0) > 0;
  const mustAsk = (base === null || needsWhole) && !haveWhole;
  const busyAttempt = current && 'busy' in current ? current.busy : 0;

  useEffect(() => {
    if (!mustAsk) return;
    const ctrl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | null = null;
    transport('record', { op: 'record', id }, ctrl.signal).then(
      (a) => {
        if (ctrl.signal.aborted) return;
        if (isBusy(a)) {
          const n = busyAttempt + 1;
          setFetched({ id, busy: n });
          // The same spread, growing delay as the parts runner uses for busy answers.
          const delay = Math.min(10_000, Math.max(a.status.retry_after_ms, 250) * 2 ** (n - 1)) * (0.5 + Math.random());
          timer = setTimeout(() => setAttempt((x) => x + 1), delay);
        } else setFetched({ id, answer: a });
      },
      (e: unknown) => {
        if (!ctrl.signal.aborted) setFetched({ id, error: e instanceof ApiError ? e.message : String(e) });
      },
    );
    return () => {
      ctrl.abort();
      if (timer !== null) clearTimeout(timer);
    };
    // `busyAttempt` is read for the delay only; `attempt` re-asks.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, mustAsk, attempt, transport]);

  const retry = useCallback(() => {
    setFetched(null);
    setAttempt((x) => x + 1);
  }, []);

  let shown: Shown;
  if (current && 'answer' in current) {
    const a = current.answer;
    if (isGone(a)) shown = base ? { kind: 'found', rec: base, whole: false, fetchingWhole: false, wholeError: 'the record no longer exists' } : { kind: 'gone' };
    else shown = { kind: 'found', rec: { row: a.record, resource: a.resource, scope: a.scope }, whole: true, fetchingWhole: false, wholeError: null };
  } else if (base) {
    const error = current && 'error' in current ? current.error : null;
    shown = { kind: 'found', rec: base, whole: (base.row.cut?.length ?? 0) === 0, fetchingWhole: needsWhole && error === null, wholeError: error };
  } else if (current && 'error' in current) shown = { kind: 'failed', message: current.error };
  else if (current && 'busy' in current) shown = { kind: 'busy', attempt: current.busy };
  else shown = { kind: 'loading' };
  return { shown, retry };
}
