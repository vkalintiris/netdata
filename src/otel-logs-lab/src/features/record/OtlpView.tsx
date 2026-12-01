// The record as OTLP JSON, with copy. Cut values are asked whole when this tab opens, so that what is
// copied is the record, not a shortened one.

import { useMemo, useState } from 'react';
import type { LoadedRow } from '../../state/rows';
import { otlpOf } from './model';
import type { WholeState } from './RecordFields';

export function OtlpView({ rec, whole }: { rec: LoadedRow; whole: WholeState }) {
  const text = useMemo(() => JSON.stringify(otlpOf(rec.row, rec.resource, rec.scope), null, 2), [rec]);
  const [copied, setCopied] = useState<'yes' | 'failed' | null>(null);
  const copy = () => {
    const done = navigator.clipboard?.writeText(text);
    if (!done) return setCopied('failed');
    done.then(
      () => setCopied('yes'),
      () => setCopied('failed'),
    );
    setTimeout(() => setCopied(null), 2000);
  };
  return (
    <div className="flex min-h-0 flex-col gap-1" data-testid="record-otlp">
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" className="rounded border border-line px-2 py-0.5" onClick={copy}>
          Copy JSON
        </button>
        <span role="status" className="text-xs text-muted">
          {copied === 'yes' ? 'Copied.' : copied === 'failed' ? 'The browser did not allow copying.' : ''}
        </span>
        <span className="text-xs text-muted">One LogRecord with its resource and scope; values as the plugin sends them: text.</span>
      </div>
      {!whole.whole ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="otlp-cut">
          {whole.fetching ? 'Some values were cut; loading them whole…' : `Some values are shown cut${whole.error ? `: ${whole.error}` : ''}.`}
        </div>
      ) : null}
      <pre className="overflow-auto whitespace-pre-wrap break-all rounded border border-line bg-bg p-1 text-xs" data-testid="otlp-json">
        {text}
      </pre>
    </div>
  );
}
