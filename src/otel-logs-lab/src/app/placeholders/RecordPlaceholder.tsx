// The record panel's placeholder: the record asked with `record`, or "gone". The record feature
// replaces it (inventory U25 to U28).

import { useEffect, useState } from 'react';
import { ApiError } from '../../api/client';
import { useTransport } from '../../api/useParts';
import { isBusy, isGone, type RecordAnswer } from '../../api/wire';
import { closeRecord, openRecord } from '../../state/actions';
import { rowsStore, useCurrentRow } from '../../state/rows';
import { useAddress } from '../../state/store';

type Loaded = { id: string; answer: RecordAnswer } | { id: string; error: string };

export function RecordPlaceholder() {
  const { rec } = useAddress();
  const transport = useTransport();
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const around = useCurrentRow();

  // Tells the rest of the page which loaded row is shown, so that previous and next work.
  useEffect(() => {
    rowsStore().setCurrent(rec);
    return () => rowsStore().setCurrent(null);
  }, [rec]);

  useEffect(() => {
    if (!rec) return;
    const ctrl = new AbortController();
    transport('record', { op: 'record', id: rec }, ctrl.signal).then(
      (a) => setLoaded(isBusy(a) ? { id: rec, error: 'the plugin is busy' } : { id: rec, answer: a }),
      (e: unknown) => {
        if (!ctrl.signal.aborted) setLoaded({ id: rec, error: e instanceof ApiError ? e.message : String(e) });
      },
    );
    return () => ctrl.abort();
  }, [rec, transport]);

  // An answer to another record is never shown.
  const current = loaded && loaded.id === rec ? loaded : null;
  return (
    <div data-testid="record-probe">
      <div className="flex items-center justify-between">
        <span className="font-semibold">Record</span>
        <span className="flex gap-1">
          <button type="button" className="rounded border border-line px-1 disabled:opacity-40" disabled={!around.previous} onClick={() => around.previous && openRecord(around.previous)}>
            Previous
          </button>
          <button type="button" className="rounded border border-line px-1 disabled:opacity-40" disabled={!around.next} onClick={() => around.next && openRecord(around.next)}>
            Next
          </button>
          <button type="button" className="rounded border border-line px-1" onClick={closeRecord}>
            Close
          </button>
        </span>
      </div>
      {!current ? (
        <div className="text-muted">loading</div>
      ) : 'error' in current ? (
        <div className="text-red-700 dark:text-red-300">{current.error}</div>
      ) : isGone(current.answer) ? (
        <div data-testid="record-gone">This record no longer exists.</div>
      ) : (
        <pre className="mt-1 overflow-auto whitespace-pre-wrap break-all text-xs">
          {JSON.stringify({ ...current.answer.record, fields: current.answer.record.fields.length + ' fields' }, null, 1)}
        </pre>
      )}
    </div>
  );
}
