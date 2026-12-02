// "Around this record" (design 3.6), a view over the list (the frame's `listview` slot): the lines of the
// record's source before and after it, whatever the page's query and range. Each side is one `rows`
// question anchored at the record, in a window of a day on its side; scrolling loads more at both ends up to
// the list's bound, and at a window's end the user may look a day further. The record the view is around
// (the centre, in `around`) stays marked; a line clicked opens in the record panel, and the view offers to
// re-centre on it or to go back to the centre.

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { rowsSpec, type RowsAcc } from '../../api/parts';
import { useRecord } from '../../api/record';
import { useParts, type PartsView } from '../../api/useParts';
import { parseNanos } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { issueWords, unreadableWords } from '../../lib/coverage';
import { messageText } from '../../lib/row';
import { formatNanos, precisionAmong, zoneLabel, type Zone } from '../../lib/time';
import { aroundParam, closeAroundView, openRecord } from '../../state/actions';
import { useLoadedRowsSelector, resolveRows, type LoadedRow, type LoadedRows } from '../../state/rows';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { useAddressParams, useOwnParams } from '../../state/store';
import { aroundRequests, aroundTitle, parseAround, pickSource, sourcesOf, type Source } from './around';
import { aroundStore, useAroundLines } from './aroundStore';
import { badIdWords } from './model';

/** Lines asked per page on each side. */
export const AROUND_PAGE = 100;
/** The most lines the view holds, the list's bound. */
export const AROUND_MAX = 5_000;
/** Distance in pixels from an end at which the next page is asked. */
const EDGE_PX = 300;
const LINE_PX = 22;
const SIDE_PX = 30;

const AROUND_KEYS: readonly Shortcut[] = [
  { keys: ['ArrowUp', 'ArrowDown'], label: 'Move between the lines', scope: 'around' },
  { keys: ['PageUp', 'PageDown'], label: 'Move by 20 lines', scope: 'around' },
  { keys: ['Home', 'End'], label: 'First or last loaded line', scope: 'around' },
  { keys: ['Enter'], label: 'Open the record of the line', scope: 'around' },
  { keys: ['Escape'], label: 'Back to the list', scope: 'around' },
];

export function AroundView() {
  const { rec, around, zone } = useAddressParams('rec', 'around', 'zone');
  const param = parseAround(around, rec);
  useEffect(() => () => aroundStore().clear(), []);
  if (!param)
    return (
      <div className="flex flex-col items-start gap-2 p-3" data-testid="around">
        <p>There is no record to show the lines around.</p>
        <button type="button" className="rounded border border-line px-2 py-0.5" onClick={closeAroundView}>
          ← Back to the list
        </button>
      </div>
    );
  return <Centred key={param.centre} centre={param.centre} wanted={param.source} rec={rec} zone={zone} />;
}

const sameRow = (a: LoadedRow | null, b: LoadedRow | null) => a?.row === b?.row;

/** Finds the centre record: among the rows the page holds, else with `record`. */
function Centred({ centre, wanted, rec, zone }: { centre: string; wanted: string | null; rec: string | null; zone: Zone }) {
  const select = useMemo(
    () => (s: LoadedRows) => {
      for (const r of s.rows) if (r.row.id === centre) return r;
      return null;
    },
    [centre],
  );
  const listed = useLoadedRowsSelector(select, sameRow);
  const lines = useAroundLines();
  const inView = useMemo(() => {
    for (const r of lines.rows) if (r.row.id === centre) return r;
    return null;
  }, [lines.rows, centre]);
  const [kept, setKept] = useState<LoadedRow | null>(null);
  const held = listed ?? inView;
  if (held && !sameRow(kept, held)) setKept(held);
  const base = held ?? kept;
  const view = useRecord(base ? null : centre);
  // The panel open on the same record shows this answer rather than asking `record` a second time.
  useEffect(() => {
    aroundStore().publishAsked(base ? null : { id: centre, view });
  }, [base, centre, view]);
  const asked = useMemo<LoadedRow | null>(() => (view.kind === 'found' ? { row: view.row, resource: view.resource, scope: view.scope } : null), [view]);
  const row = base ?? asked;

  if (!row) {
    let words = 'Loading the record the lines are around…';
    if (view.kind === 'gone') words = 'The record this view was around no longer exists: its file may have passed the retention.';
    else if (view.kind === 'unreadable') words = unreadableWords(view.issues);
    else if (view.kind === 'failed') words = badIdWords(view.failure) ?? `Could not load the record this view is around: ${view.message}`;
    else if (view.kind === 'busy') words = `The agent is busy; asking again (attempt ${view.attempt})…`;
    else if (view.kind === 'retrying') words = `Could not load the record this view is around (${view.message}); trying again (attempt ${view.attempt})…`;
    return (
      <div className="flex flex-col items-start gap-2 p-3" data-testid="around" data-state={view.kind}>
        <p>{words}</p>
        <span className="flex gap-1">
          {(view.kind === 'failed' && !badIdWords(view.failure)) || view.kind === 'unreadable' ? (
            <button type="button" className="rounded border border-line px-2 py-0.5" onClick={view.retry}>
              Retry
            </button>
          ) : null}
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={closeAroundView}>
            ← Back to the list
          </button>
        </span>
      </div>
    );
  }
  const sources = sourcesOf(row.resource);
  const source = pickSource(sources, wanted);
  return <Lines key={source.key} centre={row} sources={sources} source={source} rec={rec} zone={zone} />;
}

function Lines({ centre, sources, source, rec, zone }: { centre: LoadedRow; sources: Source[]; source: Source; rec: string | null; zone: Zone }) {
  const [, setOwn] = useOwnParams('record');
  const [days, setDays] = useState({ older: 1, newer: 1 });
  const [targets, setTargets] = useState({ older: AROUND_PAGE, newer: AROUND_PAGE });
  const reqs = useMemo(() => aroundRequests(centre.row, source.where, days, AROUND_PAGE), [centre.row, source, days]);
  const older = useParts(rowsSpec, reqs.older, { target: targets.older });
  const newer = useParts(rowsSpec, reqs.newer, { target: targets.newer });

  // Looking a day further asks again from the record; until the new answer has as many lines, the lines held
  // stay (the new window holds them all), so nothing jumps.
  const held = useRef<{ older: LoadedRow[]; newer: LoadedRow[] }>({ older: [], newer: [] });
  const olderNew = useMemo(() => (older.data ? resolveRows(older.data) : []), [older.data]);
  const newerNew = useMemo(() => (newer.data ? resolveRows(newer.data) : []), [newer.data]);
  const olderRows = olderNew.length >= held.current.older.length || settled(older) ? olderNew : held.current.older;
  const newerRows = newerNew.length >= held.current.newer.length || settled(newer) ? newerNew : held.current.newer;
  useEffect(() => {
    held.current = { older: olderRows, newer: newerRows };
  });

  // The lines follow the list's order: newest first puts the newer lines above the record.
  const { order } = useAddressParams('order');
  const topSide: 'older' | 'newer' = order === 'newest' ? 'newer' : 'older';
  const bottomSide: 'older' | 'newer' = topSide === 'newer' ? 'older' : 'newer';
  const topRows = topSide === 'newer' ? newerRows : olderRows;
  const bottomRows = topSide === 'newer' ? olderRows : newerRows;
  const topView = topSide === 'newer' ? newer : older;
  const bottomView = topSide === 'newer' ? older : newer;
  const rows = useMemo(() => {
    const out: LoadedRow[] = [];
    for (let i = topRows.length - 1; i >= 0; i--) out.push(topRows[i]!);
    out.push(centre);
    for (const r of bottomRows) out.push(r);
    return out;
  }, [topRows, bottomRows, centre]);
  const centreIndex = topRows.length;
  const full = rows.length >= AROUND_MAX;

  useEffect(() => {
    aroundStore().publish(centre.row.id, source.key, rows);
  }, [centre.row.id, source.key, rows]);

  const scroller = useRef<HTMLDivElement>(null);
  const count = rows.length + 2;
  // eslint-disable-next-line react-hooks/incompatible-library
  const v = useVirtualizer({
    count,
    getScrollElement: () => scroller.current,
    estimateSize: (i) => (i === 0 || i === count - 1 ? SIDE_PX : LINE_PX),
    overscan: 30,
    getItemKey: (i) => (i === 0 ? topSide : i === count - 1 ? bottomSide : rows[i - 1]!.row.id),
  });

  const centred = useRef(false);
  const seenTop = useRef(0);
  // Both sides' first answers, so that the lines below exist and the record can sit in the middle.
  const ready = (p: PartsView<RowsAcc>) => p.data !== null || p.state.kind === 'failed' || p.state.kind === 'complete' || p.state.kind === 'incomplete';
  const olderReady = ready(older) && ready(newer);
  const centreOn = (index: number) => {
    const el = scroller.current;
    if (!el) return;
    el.scrollTop = Math.max(0, SIDE_PX + index * LINE_PX - (el.clientHeight - LINE_PX) / 2);
  };
  // First: the record to the middle once both sides have answered. Then: lines added above keep the
  // lines in view where they were.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    if (!centred.current) {
      if (olderReady) {
        centreOn(centreIndex);
        centred.current = true;
      }
    } else if (topRows.length > seenTop.current) el.scrollTop += (topRows.length - seenTop.current) * LINE_PX;
    seenTop.current = topRows.length;
  });

  const canMore = (p: PartsView<RowsAcc>) => !full && p.hasMore && (p.state.kind === 'complete' || p.state.kind === 'incomplete');
  const nearEnds = () => {
    const el = scroller.current;
    if (!el || !centred.current) return;
    if (el.scrollTop < EDGE_PX && canMore(topView)) topView.more(AROUND_PAGE);
    if (el.scrollHeight - el.scrollTop - el.clientHeight < EDGE_PX && canMore(bottomView)) bottomView.more(AROUND_PAGE);
  };
  // A view not yet filled asks more by itself, as scrolling would.
  useEffect(nearEnds);

  const further = (side: 'older' | 'newer') => {
    setTargets((t) => ({ ...t, [side]: Math.max(AROUND_PAGE, (side === 'older' ? olderRows : newerRows).length + AROUND_PAGE) }));
    setDays((d) => ({ ...d, [side]: d[side] + 1 }));
  };

  // The keyboard's line: the open record when the view holds it, else the centre.
  const [cursor, setCursor] = useState<string | null>(null);
  const [cursorRec, setCursorRec] = useState(rec);
  if (rec !== cursorRec) {
    setCursorRec(rec);
    if (rec !== null && rows.some((r) => r.row.id === rec)) setCursor(rec);
  }
  let cursorIndex = cursor === null ? -1 : rows.findIndex((r) => r.row.id === cursor);
  if (cursorIndex < 0) cursorIndex = rec !== null ? rows.findIndex((r) => r.row.id === rec) : -1;
  if (cursorIndex < 0) cursorIndex = centreIndex;

  // The line the open record moved to (Previous, Next in the panel) comes into view.
  useEffect(() => {
    const el = scroller.current;
    if (!el || !centred.current || rec === null) return;
    const i = rows.findIndex((r) => r.row.id === rec);
    if (i < 0) return;
    const top = SIDE_PX + i * LINE_PX;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + LINE_PX > el.scrollTop + el.clientHeight) el.scrollTop = top + LINE_PX - el.clientHeight;
    // Only when the open record changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rec]);

  useEffect(() => {
    if (document.activeElement === document.body || document.activeElement === null) scroller.current?.focus({ preventScroll: true });
  }, []);

  useShortcuts(AROUND_KEYS);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      closeAroundView();
      return;
    }
    let to = cursorIndex;
    if (e.key === 'ArrowUp') to--;
    else if (e.key === 'ArrowDown') to++;
    else if (e.key === 'PageUp') to -= 20;
    else if (e.key === 'PageDown') to += 20;
    else if (e.key === 'Home') to = 0;
    else if (e.key === 'End') to = rows.length - 1;
    else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      openRecord(rows[cursorIndex]!.row.id);
      return;
    } else return;
    e.preventDefault();
    to = Math.max(0, Math.min(rows.length - 1, to));
    setCursor(rows[to]!.row.id);
    const el = scroller.current;
    if (el) {
      const top = SIDE_PX + to * LINE_PX;
      if (top < el.scrollTop) el.scrollTop = top;
      else if (top + LINE_PX > el.scrollTop + el.clientHeight) el.scrollTop = top + LINE_PX - el.clientHeight;
    }
  };

  const otherOpen = rec !== null && rec !== centre.row.id;
  const otherHeld = otherOpen && rows.some((r) => r.row.id === rec);
  // A wider source shows each line's own narrowest source, so that lines of other pods can be told apart.
  const column = source.key !== sources[0]!.key && sources[0]!.key !== 'service' ? sources[0]!.key : null;
  const before = rows[centreIndex - 1];
  const after = rows[centreIndex + 1];
  const title = aroundTitle(source, centre.row, zone, precisionAmong(before && parseNanos(before.row.t), parseNanos(centre.row.t), after && parseNanos(after.row.t)));
  const btn = 'rounded border border-line px-1.5 py-0.5 disabled:opacity-40';

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="around" data-older={older.state.kind} data-newer={newer.state.kind} role="region" aria-label="Lines around a record">
      <div className="flex shrink-0 flex-col gap-1 border-b border-line px-3 py-1.5">
        <div className="flex min-w-0 items-center gap-2">
          <button type="button" className={`${btn} shrink-0`} onClick={closeAroundView} data-testid="around-back">
            ← Back to the list
          </button>
          <h2 className="min-w-0 truncate font-semibold" title={title} data-testid="around-title">
            {title}
          </h2>
        </div>
        <div className="flex flex-wrap items-center gap-1 text-xs">
          <span className="text-muted" id="around-sources">
            Same source, narrowest first:
          </span>
          <span className="flex min-w-0 flex-wrap gap-1" role="group" aria-labelledby="around-sources">
            {sources.map((s) => (
              <button
                key={s.key}
                type="button"
                aria-pressed={s.key === source.key}
                title={s.label}
                onClick={() => setOwn({ around: aroundParam(s.key, centre.row.id) })}
                className={`max-w-64 truncate rounded border border-line px-1.5 py-0.5 ${s.key === source.key ? 'bg-accent text-accent-fg' : ''}`}
                data-testid={`around-source-${s.key}`}
              >
                {s.label}
              </button>
            ))}
          </span>
          <span className="ml-auto text-muted tabular-nums" data-testid="around-count">
            {rows.length.toLocaleString('en-US')} {rows.length === 1 ? 'line' : 'lines'}
          </span>
        </div>
        {otherOpen ? (
          <div className="flex flex-wrap items-center gap-1 text-xs" data-testid="around-other">
            <span className="text-muted">The record panel shows another line.</span>
            {otherHeld ? (
              <button type="button" className={btn} onClick={() => setOwn({ around: aroundParam(source.key, rec!) })} data-testid="around-recentre">
                Lines around it
              </button>
            ) : null}
            <button
              type="button"
              className={btn}
              onClick={() => {
                openRecord(centre.row.id);
                centreOn(centreIndex);
              }}
              data-testid="around-return"
            >
              Back to the record of {formatNanos(parseNanos(centre.row.t), zone, { date: false, precision: 'ms' })}
            </button>
          </div>
        ) : null}
      </div>
      <div
        ref={scroller}
        onScroll={nearEnds}
        onKeyDown={onKeyDown}
        tabIndex={0}
        role="listbox"
        aria-label={`${title}. Arrow keys move, Enter opens a line in the record panel, Escape goes back to the list.`}
        aria-activedescendant={rows[cursorIndex] ? `around-line-${cursorIndex}` : undefined}
        className="relative min-h-0 flex-1 overflow-auto font-mono text-xs outline-none focus-visible:ring-2 focus-visible:ring-accent"
        data-testid="around-scroll"
      >
        <div style={{ height: v.getTotalSize(), position: 'relative' }}>
          {v.getVirtualItems().map((it) => {
            const style = { position: 'absolute' as const, top: it.start, left: 0, right: 0, height: it.size };
            if (it.index === 0)
              return (
                <div key={topSide} style={style}>
                  <SideLine view={topView} side={topSide} days={days[topSide]} full={full} onFurther={() => further(topSide)} />
                </div>
              );
            if (it.index === count - 1)
              return (
                <div key={bottomSide} style={style}>
                  <SideLine view={bottomView} side={bottomSide} days={days[bottomSide]} full={full} onFurther={() => further(bottomSide)} />
                </div>
              );
            const i = it.index - 1;
            const lr = rows[i]!;
            const prev = rows[i - 1];
            const next = rows[i + 1];
            return (
              <Line
                key={lr.row.id}
                index={i}
                lr={lr}
                zone={zone}
                precision={precisionAmong(prev && parseNanos(prev.row.t), parseNanos(lr.row.t), next && parseNanos(next.row.t))}
                style={style}
                centre={i === centreIndex}
                open={lr.row.id === rec}
                cursor={i === cursorIndex}
                column={column}
                onOpen={() => {
                  setCursor(lr.row.id);
                  openRecord(lr.row.id);
                }}
              />
            );
          })}
        </div>
      </div>
    </div>
  );
}

function settled(p: PartsView<RowsAcc>): boolean {
  return p.state.kind === 'complete' || p.state.kind === 'incomplete' || p.state.kind === 'failed';
}

function Line({
  index,
  lr,
  zone,
  precision,
  style,
  centre,
  open,
  cursor,
  column,
  onOpen,
}: {
  index: number;
  lr: LoadedRow;
  zone: Zone;
  /** Nanoseconds where a neighbouring line shares the millisecond, as in the list. */
  precision: 'ms' | 'ns';
  style: CSSProperties;
  centre: boolean;
  open: boolean;
  cursor: boolean;
  column: string | null;
  onOpen(): void;
}) {
  const row = lr.row;
  const ns = parseNanos(row.t);
  let own: string | null = null;
  if (column) for (const [k, val] of lr.resource) if (k === column) own = val;
  const text = messageText(row);
  return (
    <div
      id={`around-line-${index}`}
      role="option"
      aria-selected={cursor}
      aria-current={open ? 'true' : undefined}
      style={style}
      onClick={onOpen}
      title={`${formatNanos(ns, zone, { precision: 'ns' })} ${zoneLabel(zone, Number(ns / 1_000_000n))}: click to open this record`}
      className={`flex cursor-pointer items-center gap-2 border-l-4 px-2 hover:bg-accent/10 ${centre ? 'border-accent bg-accent/15 font-semibold' : 'border-transparent'} ${open ? 'bg-accent/25' : ''} ${cursor ? 'outline outline-1 -outline-offset-1 outline-accent' : ''}`}
      data-testid={centre ? 'around-record' : 'around-line'}
      data-id={row.id}
      data-open={open || undefined}
    >
      <span className="shrink-0 tabular-nums text-muted">{formatNanos(ns, zone, { precision })}</span>
      <LevelMark level={row.level} />
      {column ? (
        <span className="w-40 shrink-0 truncate text-muted" title={own ?? undefined}>
          {own ?? '–'}
        </span>
      ) : null}
      <span className="min-w-0 flex-1 truncate">{text.length > 2000 ? text.slice(0, 2000) : text}</span>
      {centre ? <span className="shrink-0 rounded bg-accent px-1 font-sans text-accent-fg">the view is around this</span> : null}
      {open ? <span className="shrink-0 rounded border border-accent px-1 font-sans">open</span> : null}
      {centre || open ? <span className="sr-only">{`${centre ? ', the record this view is around' : ''}${open ? ', shown in the record panel' : ''}`}</span> : null}
    </div>
  );
}

/** One side's state in words, with what can be done next. */
function SideLine({ view, side, days, full, onFurther }: { view: PartsView<RowsAcc>; side: 'older' | 'newer'; days: number; full: boolean; onFurther(): void }) {
  const s = view.state;
  const btn = 'rounded border border-line px-1.5 py-0 font-sans';
  let body;
  if (s.kind === 'idle' || s.kind === 'loading') body = <span>loading {side} lines…</span>;
  else if (s.kind === 'busy') body = <span>The agent is busy; asking again (attempt {s.attempt})…</span>;
  else if (s.kind === 'counting')
    body =
      s.waiting === null ? (
        <span>loading {side} lines…</span>
      ) : (
        <span className="flex items-center gap-1">
          {s.waiting === 'budget' ? 'Paused after 20 s of work on the agent.' : 'Stopped.'}
          <button type="button" className={btn} onClick={view.continue}>
            Continue
          </button>
        </span>
      );
  else if (s.kind === 'failed')
    body = (
      <span className="flex items-center gap-1 text-red-700 dark:text-red-300">
        Could not load {side} lines: {s.message}
        {s.retryAt === null ? (
          <button type="button" className={btn} onClick={view.retry}>
            Retry
          </button>
        ) : (
          <span>; trying again…</span>
        )}
      </span>
    );
  else if (full && view.hasMore)
    body = <span>{AROUND_MAX.toLocaleString('en-US')} lines held, the most this view keeps. To read further, open a line near this end and choose “Lines around it”.</span>;
  else if (view.hasMore)
    body = (
      <button type="button" className={btn} onClick={() => view.more(AROUND_PAGE)}>
        Load {side} lines
      </button>
    );
  else
    body = (
      <span className="flex items-center gap-1">
        No {side} lines within {days === 1 ? 'a day' : `${days} days`} of the record.
        <button type="button" className={btn} onClick={onFurther}>
          Look a day further
        </button>
      </span>
    );
  const issues = s.kind === 'incomplete' ? s.issues.map((i) => issueWords(i)).filter((w): w is string => w !== null) : [];
  return (
    <div className="flex h-full items-center gap-2 truncate px-3 font-sans text-muted" data-testid={`around-${side}`} data-state={s.kind} data-more={view.hasMore}>
      {body}
      {issues.length > 0 ? <span className="truncate text-amber-800 dark:text-amber-200" title={issues.join('; ')}>Not every file could be read: {issues.join('; ')}</span> : null}
    </div>
  );
}
