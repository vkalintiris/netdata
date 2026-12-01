// The record panel's placeholder: the record asked with `record`, "gone", or a file that cannot be read.
// The record feature replaces it (inventory U25 to U28).

import { useEffect } from 'react';
import { useRecord } from '../../api/record';
import { unreadableWords } from '../../lib/coverage';
import { closeRecord, openRecord } from '../../state/actions';
import { rowsStore, useCurrentRow } from '../../state/rows';
import { useAddress } from '../../state/store';

export function RecordPlaceholder() {
  const { rec } = useAddress();
  const current = useRecord(rec);
  const around = useCurrentRow();

  // Tells the rest of the page which loaded row is shown, so that previous and next work.
  useEffect(() => {
    rowsStore().setCurrent(rec);
    return () => rowsStore().setCurrent(null);
  }, [rec]);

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
      {current.kind === 'found' ? (
        <pre className="mt-1 overflow-auto whitespace-pre-wrap break-all text-xs">
          {JSON.stringify({ ...current.row, body: current.row.body === undefined ? undefined : `${current.row.body.length} characters`, fields: current.row.fields.length + ' fields' }, null, 1)}
        </pre>
      ) : current.kind === 'gone' ? (
        <div data-testid="record-gone">This record no longer exists.</div>
      ) : current.kind === 'unreadable' || current.kind === 'failed' ? (
        <div className="text-red-700 dark:text-red-300">
          {current.kind === 'unreadable' ? unreadableWords(current.issues) : current.message}{' '}
          <button type="button" className="rounded border border-line px-1" onClick={current.retry}>
            Retry
          </button>
        </div>
      ) : (
        <div className="text-muted">loading</div>
      )}
    </div>
  );
}
