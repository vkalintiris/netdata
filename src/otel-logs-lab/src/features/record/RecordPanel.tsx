// The record panel (design 3.6): beside the list, or over it on narrow windows (the frame places it). It owns
// `rec` (the record shown); "Around this record" opens a view over the list (`AroundView`), whose lines the
// panel's Previous and Next walk while it is open.

import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { encodeAddress } from '../../state/address';
import { AROUND_VIEW, aroundParam, closeRecord, openAroundView, openRecord, showTraceLogs } from '../../state/actions';
import { notify } from '../../state/announce';
import { copyText } from '../page/link';
import { openDialog } from '../page/ui';
import { useNarrow } from '../../state/frame';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { rowsStore, useCurrentRow } from '../../state/rows';
import { addressStore, useAddressParams, useOwnParams } from '../../state/store';
import { parseAround, sourcesOf } from './around';
import { aroundStore, useAroundLines } from './aroundStore';
import { badIdWords, recordLinkAddress, type GroupId } from './model';
import { OtlpView } from './OtlpView';
import { RecordFields, type WholeState } from './RecordFields';
import { useShownRecord } from './useRecord';
import { NOT_IN_QUESTION_WORDS, useInQuestion } from './inQuestion';

const RECORD_KEYS: readonly Shortcut[] = [{ keys: ['ArrowUp', 'ArrowDown'], label: 'Previous or next record', scope: 'record' }];

export function RecordPanel() {
  const [own] = useOwnParams('record');
  useShortcuts(RECORD_KEYS);
  return own.rec === null ? null : <Panel id={own.rec} />;
}

type Tab = 'record' | 'json';

/** Previous and next: the view's lines while the view around a record is open, else the list's rows. */
function neighbours(id: string, inView: boolean, list: { previous: string | null; next: string | null }): { previous: string | null; next: string | null; where: 'list' | 'view' } {
  if (!inView) return { previous: list.previous, next: list.next, where: 'list' };
  const s = aroundStore();
  return { previous: s.neighbour(id, -1), next: s.neighbour(id, 1), where: 'view' };
}

function Panel({ id }: { id: string }) {
  const [own, setOwn] = useOwnParams('record');
  const { zone, lv, anchor } = useAddressParams('zone', 'lv', 'anchor');
  const narrow = useNarrow();
  const viewOpen = lv === AROUND_VIEW;
  const list = useCurrentRow();
  // Read so that the panel follows the view's lines as they load.
  const lines = useAroundLines();
  const nav = neighbours(id, viewOpen, list);
  const [tab, setTab] = useState<Tab>('record');
  // Asked whole for one record at a time: on demand, or because the JSON tab shows it.
  const [wholeFor, setWholeFor] = useState<string | null>(null);
  const { shown, retryWhole } = useShownRecord(id, wholeFor === id || tab === 'json');
  const [folded, setFolded] = useState<ReadonlySet<GroupId>>(new Set());
  const root = useRef<HTMLDivElement>(null);

  // Tells the rest of the page which loaded row is shown, so that the list marks it.
  useEffect(() => {
    rowsStore().setCurrent(id);
    return () => rowsStore().setCurrent(null);
  }, [id]);

  const found = shown.kind === 'found' ? shown.rec : null;
  const inQuestion = useInQuestion(found?.row ?? null);
  const centre = viewOpen ? (parseAround(own.around, id)?.centre ?? null) : null;

  const whole: WholeState = {
    whole: shown.kind === 'found' && shown.whole,
    final: shown.kind === 'found' && shown.final,
    fetching: shown.kind === 'found' && shown.fetchingWhole,
    error: shown.kind === 'found' ? shown.wholeError : null,
    load: () => {
      if (wholeFor === id && shown.kind === 'found' && shown.wholeError) retryWhole();
      setWholeFor(id);
    },
  };

  const move = (to: string | null) => {
    if (!to) return;
    openRecord(to);
    // The button or value that had the focus may be gone with the old record; the panel keeps it.
    root.current?.focus();
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
    const t = e.target as HTMLElement;
    if (t.closest('input, textarea, select, [contenteditable="true"], [role="menu"], [data-testid="big-text"]')) return;
    if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      move(e.key === 'ArrowUp' ? nav.previous : nav.next);
    }
  };

  // While the view is open, closing the panel leaves the view (it is around its own record).
  const close = () => (viewOpen ? setOwn({ rec: null }) : closeRecord());

  const copyLink = () => {
    if (!found) return;
    const s = addressStore().get();
    const search = encodeAddress(recordLinkAddress(s.address, s.resolvedAt, found.row), s.unknown);
    const url = `${window.location.origin}${window.location.pathname}${search}`;
    // A refused copy offers the link to copy by hand, as the bar's "Copy link" does.
    void copyText(url).then((ok) => (ok ? notify('Link to this record copied.', 4000) : openDialog({ kind: 'link', url })));
  };

  const openAround = () => {
    if (!found) return;
    const sources = sourcesOf(found.resource);
    aroundStore().publish(found.row.id, null, [found]);
    // On narrow windows the panel would cover the view: the view shows, and a line opens the panel again.
    openAroundView(sources[0]!.key, found.row.id, narrow);
  };

  const btn = 'rounded border border-line px-1.5 py-0.5 disabled:opacity-40';
  const tabBtn = (t: Tab, label: string) => (
    <button
      type="button"
      role="tab"
      aria-selected={tab === t}
      onClick={() => setTab(t)}
      className={`rounded-t border-b-2 px-2 py-0.5 ${tab === t ? 'border-accent font-semibold' : 'border-transparent text-muted'}`}
    >
      {label}
    </button>
  );
  const walking = nav.where === 'view' ? 'line of the view' : 'loaded row';

  return (
    <div
      ref={root}
      tabIndex={-1}
      onKeyDown={onKeyDown}
      aria-label="Record"
      role="region"
      className="flex h-full min-h-0 flex-col gap-2 outline-none"
      data-testid="record-panel"
      data-record={id}
    >
      <div className="flex flex-wrap items-center justify-between gap-1">
        <span className="font-semibold">Record</span>
        <span className="flex flex-wrap gap-1">
          <button type="button" className={btn} disabled={!nav.previous} onClick={() => move(nav.previous)} title={`Previous ${walking} (Arrow Up)`}>
            ↑ Previous
          </button>
          <button type="button" className={btn} disabled={!nav.next} onClick={() => move(nav.next)} title={`Next ${walking} (Arrow Down)`}>
            ↓ Next
          </button>
          <button type="button" className={btn} onClick={close} title={viewOpen ? 'Close the record; the lines around stay' : 'Close the record'}>
            Close
          </button>
        </span>
      </div>

      {found && inQuestion === 'no' && !viewOpen ? (
        <p className="text-xs text-muted" data-testid="record-not-in-question">
          {NOT_IN_QUESTION_WORDS}
        </p>
      ) : null}

      {found ? (
        <div className="flex flex-wrap items-center gap-1" data-testid="record-actions">
          <button type="button" className={btn} onClick={copyLink}>
            Copy link to this record
          </button>
          {found.row.trace_id ? (
            <button
              type="button"
              className={btn}
              title="Sets the query to this trace id and the range to an hour on each side of this record"
              onClick={() => showTraceLogs(found.row.trace_id!, found.row.t)}
            >
              Logs of this trace
            </button>
          ) : null}
          {viewOpen && centre === id ? null : (
            <button
              type="button"
              className={btn}
              title="The lines of the same source before and after this record, whatever the filters"
              onClick={() => (viewOpen ? setOwn({ around: aroundParam(lines.source ?? parseAround(own.around, id)?.source ?? 'service', id) }) : openAround())}
              data-testid="open-around"
            >
              {viewOpen ? 'Lines around this one' : 'Around this record'}
            </button>
          )}
        </div>
      ) : null}

      <div role="tablist" aria-label="Record views" className="flex gap-1 border-b border-line">
        {tabBtn('record', 'Fields')}
        {tabBtn('json', 'OTLP JSON')}
      </div>

      {/* `relative`: the positioned words for screen readers inside scroll with the panel (not with the frame's overlay). */}
      <div className="relative flex min-h-0 flex-1 flex-col overflow-auto" role="tabpanel">
        {shown.kind === 'loading' ? (
          <div className="text-muted">loading the record…</div>
        ) : shown.kind === 'busy' ? (
          <div className="text-muted">The agent is busy; asking again (attempt {shown.attempt})…</div>
        ) : shown.kind === 'retrying' ? (
          <div className="text-muted">
            Could not load the record ({shown.message}); trying again (attempt {shown.attempt})…
          </div>
        ) : shown.kind === 'failed' && badIdWords(shown.failure) ? (
          <div data-testid="record-bad-id">{badIdWords(shown.failure)}</div>
        ) : shown.kind === 'failed' ? (
          <div className="text-red-700 dark:text-red-300" data-testid="record-failed">
            Could not load the record: {shown.message}{' '}
            <button type="button" className={btn} onClick={shown.retry}>
              Retry
            </button>
          </div>
        ) : shown.kind === 'unreadable' ? (
          <div className="text-amber-800 dark:text-amber-200" data-testid="record-unreadable">
            {shown.words}{' '}
            <button type="button" className={btn} onClick={shown.retry}>
              Retry
            </button>
          </div>
        ) : shown.kind === 'too_large' ? (
          <div className="text-amber-800 dark:text-amber-200" data-testid="record-too-large">
            {shown.words}
          </div>
        ) : shown.kind === 'gone' ? (
          <div data-testid="record-gone">
            This record no longer exists: its file may have passed the retention.
            {anchor?.startsWith('t:') && !viewOpen ? ' The list shows the lines of its time.' : ''}
          </div>
        ) : tab === 'json' ? (
          <OtlpView rec={shown.rec} whole={whole} />
        ) : (
          <RecordFields
            rec={shown.rec}
            zone={zone}
            whole={whole}
            folded={folded}
            onFold={(g) =>
              setFolded((f) => {
                const n = new Set(f);
                if (n.has(g)) n.delete(g);
                else n.add(g);
                return n;
              })
            }
          />
        )}
      </div>
    </div>
  );
}
