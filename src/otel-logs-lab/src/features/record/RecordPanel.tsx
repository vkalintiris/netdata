// The record panel (design 3.6): beside the list, or over it on narrow windows (the frame places it).
// It owns `rec` (the record shown) and `around` (the source of the around view, when that view is open).

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { encodeAddress } from '../../state/address';
import { closeRecord, openRecord } from '../../state/actions';
import { rowsStore, useCurrentRow } from '../../state/rows';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { showTraceLogs } from './actions';
import { AroundView } from './AroundView';
import { pickSource, recordLinkAddress, sourcesOf, traceLogs, type GroupId } from './model';
import { OtlpView } from './OtlpView';
import { RecordFields, type WholeState } from './RecordFields';
import { useRecord } from './useRecord';

export function RecordPanel() {
  const [own] = useOwnParams('record');
  return own.rec === null ? null : <Panel id={own.rec} around={own.around} />;
}

type Tab = 'record' | 'json' | 'around';

function Panel({ id, around }: { id: string; around: string | null }) {
  const [, setOwn] = useOwnParams('record');
  const { address } = useAddressState();
  const zone = address.zone;
  const nav = useCurrentRow();
  const [view, setView] = useState<'record' | 'json'>('record');
  const tab: Tab = around !== null ? 'around' : view;
  // Asked whole for one record at a time: on demand, or because the JSON tab shows it.
  const [wholeFor, setWholeFor] = useState<string | null>(null);
  const { shown, retry } = useRecord(id, wholeFor === id || tab === 'json');
  const [folded, setFolded] = useState<ReadonlySet<GroupId>>(new Set());
  const [notice, setNotice] = useState('');
  const root = useRef<HTMLDivElement>(null);

  // Tells the rest of the page which loaded row is shown, so that previous and next work.
  useEffect(() => {
    rowsStore().setCurrent(id);
    return () => rowsStore().setCurrent(null);
  }, [id]);

  const found = shown.kind === 'found' ? shown.rec : null;
  const sources = useMemo(() => (found ? sourcesOf(found.resource) : []), [found]);
  const source = sources.length > 0 ? pickSource(sources, around) : null;
  const trace = found ? traceLogs(found.row) : null;

  const whole: WholeState = {
    whole: shown.kind === 'found' && shown.whole,
    fetching: shown.kind === 'found' && shown.fetchingWhole,
    error: shown.kind === 'found' ? shown.wholeError : null,
    load: () => {
      if (wholeFor === id && shown.kind === 'found' && shown.wholeError) retry();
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
    if (tab === 'around' || e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
    const t = e.target as HTMLElement;
    if (t.closest('input, textarea, select, [contenteditable="true"], [role="menu"]')) return;
    if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      move(e.key === 'ArrowUp' ? nav.previous : nav.next);
    }
  };

  const say = (text: string) => {
    setNotice(text);
    setTimeout(() => setNotice((n) => (n === text ? '' : n)), 2500);
  };

  const copyLink = () => {
    if (!found) return;
    const s = addressStore().get();
    const search = encodeAddress(recordLinkAddress(s.address, s.resolvedAt, found.row), s.unknown);
    const url = `${window.location.origin}${window.location.pathname}${search}`;
    const done = navigator.clipboard?.writeText(url);
    if (!done) return say('The browser did not allow copying.');
    done.then(
      () => say('Link copied.'),
      () => say('The browser did not allow copying.'),
    );
  };

  const btn = 'rounded border border-line px-1.5 py-0.5 disabled:opacity-40';
  const tabBtn = (t: Tab, label: string, onSelect: () => void, disabled = false) => (
    <button
      type="button"
      role="tab"
      aria-selected={tab === t}
      disabled={disabled}
      onClick={onSelect}
      className={`rounded-t border-b-2 px-2 py-0.5 disabled:opacity-40 ${tab === t ? 'border-accent font-semibold' : 'border-transparent text-muted'}`}
    >
      {label}
    </button>
  );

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
          <button type="button" className={btn} disabled={!nav.previous} onClick={() => move(nav.previous)} title="Previous loaded row (Arrow Up)">
            ↑ Previous
          </button>
          <button type="button" className={btn} disabled={!nav.next} onClick={() => move(nav.next)} title="Next loaded row (Arrow Down)">
            ↓ Next
          </button>
          <button type="button" className={btn} onClick={closeRecord}>
            Close
          </button>
        </span>
      </div>

      {found ? (
        <div className="flex flex-wrap items-center gap-1" data-testid="record-actions">
          <button type="button" className={btn} onClick={copyLink}>
            Copy link to this record
          </button>
          {trace ? (
            <button
              type="button"
              className={btn}
              title="Sets the query to this trace id and the range to an hour on each side of this record"
              onClick={() => showTraceLogs(trace.where, trace.window)}
            >
              Logs of this trace
            </button>
          ) : null}
          <span role="status" className="text-xs text-muted">
            {notice}
          </span>
        </div>
      ) : null}

      <div role="tablist" aria-label="Record views" className="flex gap-1 border-b border-line">
        {tabBtn('record', 'Fields', () => {
          setView('record');
          setOwn({ around: null });
        })}
        {tabBtn('json', 'OTLP JSON', () => {
          setView('json');
          setOwn({ around: null });
        })}
        {tabBtn('around', 'Around this record', () => source && setOwn({ around: source.key }), !source)}
      </div>

      <div className="flex min-h-0 flex-1 flex-col overflow-auto" role="tabpanel">
        {shown.kind === 'loading' ? (
          <div className="text-muted">loading the record…</div>
        ) : shown.kind === 'busy' ? (
          <div className="text-muted">waiting: the plugin is busy (attempt {shown.attempt})</div>
        ) : shown.kind === 'failed' ? (
          <div className="text-red-700 dark:text-red-300">
            Could not load the record: {shown.message}{' '}
            <button type="button" className={btn} onClick={retry}>
              Retry
            </button>
          </div>
        ) : shown.kind === 'gone' ? (
          <div data-testid="record-gone">This record no longer exists. Its file may have passed the retention.</div>
        ) : tab === 'around' && source ? (
          <AroundView
            key={`${shown.rec.row.id}|${source.key}`}
            rec={shown.rec}
            sources={sources}
            source={source}
            zone={zone}
            onSource={(s) => setOwn({ around: s.key })}
            onOpen={(to) => {
              setView('record');
              setOwn({ rec: to, around: null });
            }}
          />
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
