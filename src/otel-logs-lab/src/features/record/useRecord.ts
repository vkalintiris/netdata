// The record the panel shows: taken at once from the rows the page holds (the list's, or the lines of the
// view around a record), and asked with the shared `useRecord` only when it must be: the record is held by
// neither (a link), or its cut values are wanted whole (design 3.6). When the view around a record is open
// on the same record and asks for it, the panel shows the view's answer: one `record` call, not two.

import { useCallback, useMemo, useState } from 'react';
import type { ApiFailure } from '../../api/client';
import { useRecord, type RecordView } from '../../api/record';
import type { Issue } from '../../api/wire';
import { unreadableWords } from '../../lib/coverage';
import { bytesText } from '../../lib/number';
import { AROUND_VIEW } from '../../state/actions';
import { useLoadedRowsSelector, type LoadedRow, type LoadedRows } from '../../state/rows';
import { useAddressParams } from '../../state/store';
import { parseAround } from './around';
import { useAroundLines } from './aroundStore';

export type Shown =
  | { kind: 'loading' }
  | { kind: 'busy'; attempt: number }
  | { kind: 'retrying'; message: string; attempt: number }
  /**
   * `whole`: every value is whole. `final`: the values cut cannot be had whole: the record came cut from
   * `record` itself, the last source (R11).
   */
  | { kind: 'found'; rec: LoadedRow; whole: boolean; final: boolean; fetchingWhole: boolean; wholeError: string | null }
  | { kind: 'gone' }
  | { kind: 'unreadable'; issues: Issue[]; words: string; retry(): void }
  | { kind: 'too_large'; words: string }
  | { kind: 'failed'; failure: ApiFailure; message: string; retry(): void };

const sameRow = (a: LoadedRow | null, b: LoadedRow | null) => a?.row === b?.row && a?.resource === b?.resource;

/** `wantWhole`: the record's cut values are wanted whole (on demand, or for the OTLP JSON). */
export function useShownRecord(id: string, wantWhole: boolean): { shown: Shown; retryWhole: () => void } {
  const select = useCallback((s: LoadedRows) => {
    for (const r of s.rows) if (r.row.id === id) return r;
    return null;
  }, [id]);
  const listed = useLoadedRowsSelector(select, sameRow);
  const lines = useAroundLines();
  const inView = useMemo(() => {
    for (const r of lines.rows) if (r.row.id === id) return r;
    return null;
  }, [lines.rows, id]);
  const held = listed ?? inView;

  // The list may let go of the row while it is shown; the panel keeps what it had.
  const [kept, setKept] = useState<LoadedRow | null>(null);
  if (held && !sameRow(kept, held)) setKept(held);
  const base = held ?? (kept?.row.id === id ? kept : null);

  const hasCut = (base?.row.cut?.length ?? 0) > 0;
  const ask = base === null || (wantWhole && hasCut);
  const { lv, around, rec } = useAddressParams('lv', 'around', 'rec');
  const viewAsks = base === null && lv === AROUND_VIEW && parseAround(around, rec)?.centre === id;
  const own = useRecord(ask && !viewAsks ? id : null);
  const view = viewAsks && lines.asked?.id === id ? lines.asked.view : own;
  // The found row is handed on as it arrived; one object per answer, so that what depends on it holds.
  const asked = useMemo<LoadedRow | null>(() => (view.kind === 'found' ? { row: view.row, resource: view.resource, scope: view.scope } : null), [view]);

  let shown: Shown;
  const askedCut = (asked?.row.cut?.length ?? 0) > 0;
  if (asked) shown = { kind: 'found', rec: asked, whole: !askedCut, final: askedCut, fetchingWhole: false, wholeError: null };
  else if (base) {
    // A record too large to answer is final too: the list's cut values are all there is.
    const final = ask && view.kind === 'too_large';
    shown = { kind: 'found', rec: base, whole: !hasCut, final, fetchingWhole: ask && pending(view), wholeError: ask && !final ? wholeError(view) : null };
  }
  else shown = alone(view);
  const retryWhole = useCallback(() => {
    if (view.kind === 'failed' || view.kind === 'unreadable') view.retry();
  }, [view]);
  return { shown, retryWhole };
}

function pending(v: RecordView): boolean {
  return v.kind === 'loading' || v.kind === 'busy' || v.kind === 'retrying';
}

function wholeError(v: RecordView): string | null {
  if (v.kind === 'gone') return 'the record no longer exists';
  if (v.kind === 'unreadable') return unreadableWords(v.issues);
  if (v.kind === 'failed') return v.message;
  return null;
}

/** The state of a record the page does not hold. */
function alone(v: RecordView): Shown {
  switch (v.kind) {
    case 'idle':
    case 'loading':
    case 'found':
      return { kind: 'loading' };
    case 'busy':
      return { kind: 'busy', attempt: v.attempt };
    case 'retrying':
      return { kind: 'retrying', message: v.message, attempt: v.attempt };
    case 'gone':
      return { kind: 'gone' };
    case 'unreadable':
      return { kind: 'unreadable', issues: v.issues, words: unreadableWords(v.issues), retry: v.retry };
    case 'too_large':
      return { kind: 'too_large', words: recordTooLargeWords(v.bytes) };
    case 'failed':
      return { kind: 'failed', failure: v.failure, message: v.message, retry: v.retry };
  }
}

/** A record the agent cannot send even with every value cut: asking again gives the same, so no Retry. */
export function recordTooLargeWords(bytes: number): string {
  return `This record is too large to show: it takes ${bytesText(bytes)}, more than the agent sends for one record, even with its values cut.`;
}
