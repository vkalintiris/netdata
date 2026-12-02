// The record as OTLP JSON, with copy. Cut values are asked whole when this tab opens, so that what is copied
// is the record, not a shortened one; a record the agent sends only cut (R11) is marked as not whole. A record of megabytes is shown in a box that lays out only the lines in
// view; the copy is still the whole text.

import { useMemo } from 'react';
import { otlpOf } from '../../lib/otlp';
import { notify } from '../../state/announce';
import type { LoadedRow } from '../../state/rows';
import { BigText } from './BigText';
import { bytesText } from './model';
import { BIG_CHARS, type WholeState } from './RecordFields';

export function OtlpView({ rec, whole }: { rec: LoadedRow; whole: WholeState }) {
  const text = useMemo(() => JSON.stringify(otlpOf(rec.row, rec.resource, rec.scope), null, 2), [rec]);
  const copy = () => {
    const done = navigator.clipboard?.writeText(text);
    if (!done) return notify('The browser did not allow copying.');
    done.then(
      () => notify(`Copied the record as OTLP JSON (${bytesText(new TextEncoder().encode(text).length)})${whole.whole ? '' : ', with some values cut'}.`),
      () => notify('The browser did not allow copying.'),
    );
  };
  return (
    <div className="flex min-h-0 flex-col gap-1" data-testid="record-otlp">
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" className="rounded border border-line px-2 py-0.5" onClick={copy}>
          {whole.whole ? 'Copy JSON' : 'Copy JSON (values cut)'}
        </button>
        <span className="text-xs text-muted">One LogRecord with its resource and scope. Values are text, as the plugin sends them.</span>
      </div>
      {!whole.whole ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="otlp-cut">
          {whole.final
            ? 'Some values are cut: the agent does not send this record whole. This JSON, and its copy, are not the whole record.'
            : whole.fetching
              ? 'Some values were cut; loading them whole…'
              : `Some values are shown cut${whole.error ? `: ${whole.error}` : ''}.`}
        </div>
      ) : null}
      {text.length > BIG_CHARS ? (
        <BigText text={text} termLen={0} current={null} label="The record as OTLP JSON" />
      ) : (
        <pre className="overflow-auto whitespace-pre-wrap break-all rounded border border-line bg-bg p-1 text-xs" data-testid="otlp-json">
          {text}
        </pre>
      )}
    </div>
  );
}
