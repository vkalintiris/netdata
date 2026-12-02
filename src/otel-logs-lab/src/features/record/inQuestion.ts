// Whether the open record is one of the lines of the current question. A record stays open while the user
// changes the question; when it no longer belongs, the panel says so in one line.

import { useMemo } from 'react';
import { rowsSpec } from '../../api/parts';
import { useParts } from '../../api/useParts';
import { parseNanos, type Query, type Row, type RowsRequest } from '../../api/wire';
import { useQuery } from '../../state/query';
import { rowsStore, useLoadedRowsSelector } from '../../state/rows';

export type InQuestion = 'yes' | 'no' | 'unknown';

export const NOT_IN_QUESTION_WORDS = 'This record is not among the lines of the current search.';

/**
 * The question asked when the record is not among the loaded rows and its time is in the window: one row
 * from the record itself (inclusive), backward. The record matches exactly when that row is the record.
 */
export function inQuestionRequest(row: Row, query: Query): RowsRequest | null {
  const s = Number(parseNanos(row.t) / 1_000_000_000n);
  if (s < query.after || s >= query.before) return null;
  return { op: 'rows', query, limit: 1, direction: 'backward', anchor: { id: row.id, inclusive: true } };
}

const loadedHas = (id: string) => () => rowsStore().indexOf(id) !== null;
const sameFlag = (a: boolean, b: boolean) => a === b;

export function useInQuestion(row: Row | null): InQuestion {
  const query = useQuery();
  const id = row?.id ?? '';
  const select = useMemo(() => loadedHas(id), [id]);
  const loaded = useLoadedRowsSelector(select, sameFlag);
  const inWindow = row !== null && inQuestionRequest(row, query) !== null;
  const request = useMemo(() => (row && !loaded ? inQuestionRequest(row, query) : null), [row, loaded, query]);
  const view = useParts(rowsSpec, request, { target: 1 });
  if (row === null) return 'unknown';
  if (loaded) return 'yes';
  if (!inWindow) return 'no';
  const first = view.data?.rows[0];
  if (first) return first.id === row.id ? 'yes' : 'no';
  return view.state.kind === 'complete' ? 'no' : 'unknown';
}
