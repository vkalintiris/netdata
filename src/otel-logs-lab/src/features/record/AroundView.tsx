// "Around this record" (design 3.6): the lines before and after the record from the same source, a view
// of its own that ignores the page's query and range. Each side is one `rows` question anchored at the
// record, in a window of a day on its side; scrolling loads more, and at a window's end the user may look
// a day further. The record stays marked in the middle.

import { useLayoutEffect, useMemo, useRef, useState, type ReactNode, type Ref } from 'react';
import { rowsSpec, type RowsAcc } from '../../api/parts';
import { useParts, type PartsView } from '../../api/useParts';
import { parseNanos, type Row } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { formatNanos, type Zone } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';
import { aroundRequests, lineText, type Source } from './model';

/** Lines asked per page on each side. */
export const AROUND_PAGE = 50;
/** Distance in pixels from an end of the list at which the next page is asked. */
const EDGE_PX = 120;

export function AroundView({
  rec,
  sources,
  source,
  zone,
  onSource,
  onOpen,
}: {
  rec: LoadedRow;
  sources: readonly Source[];
  source: Source;
  zone: Zone;
  onSource(s: Source): void;
  onOpen(id: string): void;
}) {
  const [days, setDays] = useState({ older: 1, newer: 1 });
  const reqs = useMemo(() => aroundRequests(rec.row, source.where, days, AROUND_PAGE), [rec.row, source, days]);
  const older = useParts(rowsSpec, reqs.older, { target: AROUND_PAGE });
  const newer = useParts(rowsSpec, reqs.newer, { target: AROUND_PAGE });
  const olderRows = useMemo(() => (older.data ? [...older.data.rows].reverse() : []), [older.data]);
  const newerRows = newer.data?.rows ?? [];

  const scroller = useRef<HTMLDivElement>(null);
  const marked = useRef<HTMLLIElement>(null);
  const centred = useRef(false);
  const seen = useRef({ older: 0, height: 0 });
  const olderSettled = older.state.kind !== 'loading' && older.state.kind !== 'busy';

  // First: put the record in the middle once the older side has answered. Then: when older lines are
  // added above, keep the lines in view where they were.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    if (!centred.current) {
      if (olderSettled) {
        marked.current?.scrollIntoView?.({ block: 'center' });
        centred.current = true;
      }
    } else if (olderRows.length > seen.current.older) el.scrollTop += el.scrollHeight - seen.current.height;
    seen.current = { older: olderRows.length, height: el.scrollHeight };
  });

  const canMore = (v: PartsView<RowsAcc>) => v.hasMore && (v.state.kind === 'complete' || v.state.kind === 'incomplete');
  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    if (el.scrollTop < EDGE_PX && canMore(older)) older.more();
    if (el.scrollHeight - el.scrollTop - el.clientHeight < EDGE_PX && canMore(newer)) newer.more();
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1" data-testid="around">
      <div className="flex flex-wrap items-center gap-1">
        <span className="font-semibold" data-testid="around-source">
          {source.label}
        </span>
        <span className="text-xs text-muted">· lines before and after, whatever the page's query and range</span>
      </div>
      <div className="flex flex-wrap gap-1" role="group" aria-label="Source of the lines">
        {sources.map((s) => (
          <button
            key={s.key}
            type="button"
            aria-pressed={s.key === source.key}
            title={s.label}
            onClick={() => onSource(s)}
            className={`max-w-full truncate rounded border border-line px-1.5 py-0.5 text-xs ${s.key === source.key ? 'bg-accent text-accent-fg' : ''}`}
          >
            {s.key === 'service' ? 'whole service' : s.label.split(':')[0]}
          </button>
        ))}
      </div>
      <div ref={scroller} onScroll={onScroll} className="min-h-48 flex-1 overflow-auto rounded border border-line" data-testid="around-scroll">
        <SideLine view={older} side="older" days={days.older} onFurther={() => setDays((d) => ({ ...d, older: d.older + 1 }))} />
        <ol className="font-mono text-xs" aria-label={`Lines around this record, ${source.label}`}>
          {olderRows.map((r) => (
            <Line key={r.id} row={r} zone={zone} onOpen={onOpen} />
          ))}
          <Line row={rec.row} zone={zone} onOpen={onOpen} marked itemRef={marked} />
          {newerRows.map((r) => (
            <Line key={r.id} row={r} zone={zone} onOpen={onOpen} />
          ))}
        </ol>
        <SideLine view={newer} side="newer" days={days.newer} onFurther={() => setDays((d) => ({ ...d, newer: d.newer + 1 }))} />
      </div>
    </div>
  );
}

function Line({ row, zone, onOpen, marked = false, itemRef }: { row: Row; zone: Zone; onOpen(id: string): void; marked?: boolean; itemRef?: Ref<HTMLLIElement> }) {
  const t = parseNanos(row.t);
  return (
    <li ref={itemRef} data-testid={marked ? 'around-record' : 'around-line'} data-id={row.id} aria-current={marked ? 'true' : undefined}>
      <button
        type="button"
        onClick={() => onOpen(row.id)}
        title={`${formatNanos(t, zone, { precision: 'ns' })}: open this record`}
        className={`flex w-full items-start gap-1 px-1 text-left hover:bg-accent/10 ${marked ? 'border-y-2 border-accent bg-accent/15 font-semibold' : ''}`}
      >
        <span className="shrink-0 text-muted">
          <TimeText ns={t} zone={zone} date={false} showZone={false} />
        </span>
        <LevelMark level={row.level} />
        <span className="min-w-0 truncate">{lineText(row)}</span>
        {marked ? <span className="ml-auto shrink-0 rounded bg-accent px-1 text-accent-fg">this record</span> : null}
      </button>
    </li>
  );
}

/** One side's state in words, with what can be done next. */
function SideLine({ view, side, days, onFurther }: { view: PartsView<RowsAcc>; side: 'older' | 'newer'; days: number; onFurther(): void }) {
  const s = view.state;
  const n = view.data?.rows.length ?? 0;
  const btn = 'rounded border border-line px-1.5 py-0.5';
  let body: ReactNode;
  switch (s.kind) {
    case 'idle':
    case 'loading':
      body = <span>loading {side} lines…</span>;
      break;
    case 'busy':
      body = <span>waiting: the plugin is busy (attempt {s.attempt})</span>;
      break;
    case 'counting':
      body =
        s.waiting === null ? (
          <span>searching {side} lines…</span>
        ) : (
          <span className="flex items-center gap-1">
            {s.waiting === 'budget' ? 'paused after 20 s of work on the agent' : 'stopped'}; {n} found.
            <button type="button" className={btn} onClick={view.continue}>
              Continue
            </button>
          </span>
        );
      break;
    case 'failed':
      body = (
        <span className="flex items-center gap-1 text-red-700 dark:text-red-300">
          failed: {s.message}
          <button type="button" className={btn} onClick={view.retry}>
            Retry
          </button>
        </span>
      );
      break;
    case 'complete':
    case 'incomplete':
      body = view.hasMore ? (
        <button type="button" className={btn} onClick={() => view.more()}>
          Load {side} lines
        </button>
      ) : (
        <span className="flex flex-wrap items-center gap-1">
          No {side} lines within {days === 1 ? 'a day' : `${days} days`} of this record.
          <button type="button" className={btn} onClick={onFurther}>
            Look a day further
          </button>
        </span>
      );
      break;
  }
  return (
    <div className="px-1 py-0.5 text-xs text-muted" data-testid={`around-${side}`} data-state={s.kind} data-more={view.hasMore}>
      {body}
      {s.kind === 'incomplete' ? (
        <span className="block">not every file could be read: {s.issues.map((i) => i.kind.replace('_', ' ')).join(', ')}</span>
      ) : null}
    </div>
  );
}
