// One row of the list, as a line or as a table row. Rows are memoised: a scroll renders only the rows that
// come into view. Values carry `data-path` (the path) and `data-nth` (which of its values) so that the list's
// one value menu can find them; `data-slot` numbers them for the keyboard.

import { memo, type ReactNode } from 'react';
import { parseNanos } from '../../api/wire';
import { FieldMark } from '../../components/FieldMark';
import { LevelMark } from '../../components/LevelMark';
import { shortName } from '../../lib/fieldpath';
import { formatNanos, zoneLabel, type Zone } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';
import { SERVICE_KEY, messageFieldOf, pairsOf, serviceOf, valuesOrNone } from '../../lib/row';
import { clip, pairsWithin, searches, segments, type Highlight } from './text';
import { Truncate } from '../../components/Truncate';

export interface RowLook {
  lr: LoadedRow;
  zone: Zone;
  precision: 'ms' | 'ns';
  wrap: boolean;
  /** Characters the message area can show. */
  budget: number;
  hl: Highlight | null;
  /** The keyboard's row, and its value slot. */
  cursor: boolean;
  slot: number | null;
  /** The row whose record is open. */
  open: boolean;
  /** Added by live mode. */
  fresh: boolean;
  /** The page's compact density: tighter rows. */
  compact: boolean;
}

/** The plugin orders a record by its own time or, when it has none, by the time it was observed (R4). */
const OBSERVED_MARK = { letter: 'o', name: 'the time it was observed: the record has no time of its own' };

function Marked({ value, hl }: { value: string; hl: Highlight | null }) {
  const parts = segments(value, hl);
  if (parts.length === 1 && !parts[0]!.mark) return <>{value}</>;
  return (
    <>
      {parts.map((s, i) =>
        s.mark ? (
          <mark key={i} className="rounded-sm bg-amber-200 text-inherit underline decoration-amber-700 dark:bg-amber-700/60">
            {s.text}
          </mark>
        ) : (
          <span key={i}>{s.text}</span>
        ),
      )}
    </>
  );
}

function TimeCell({ lr, zone, precision }: { lr: LoadedRow; zone: Zone; precision: 'ms' | 'ns' }) {
  const ns = parseNanos(lr.row.t);
  const mark = lr.row.t_source === 'observed' ? OBSERVED_MARK : null;
  const ms = Number(ns / 1_000_000n);
  return (
    <span className="inline-flex shrink-0 items-baseline gap-0.5 tabular-nums text-muted" title={`${formatNanos(ns, zone, { precision: 'ns' })} ${zoneLabel(zone, ms)}`}>
      <TimeDigits text={formatNanos(ns, zone, { precision })} ns={precision === 'ns'} />
      {mark ? (
        <span className="rounded-sm border border-line px-0.5 text-[10px] leading-none" title={`Ordered by ${mark.name}`} data-tsource={lr.row.t_source}>
          {mark.letter}
          <span className="sr-only">{`, ordered by ${mark.name}`}</span>
        </span>
      ) : (
        <span className="w-[1.1em]" aria-hidden />
      )}
    </span>
  );
}

/**
 * The time in a column of fixed width. The six digits below the millisecond, shown only where a neighbour
 * shares the millisecond, are dimmer, so the column still reads as aligned on the milliseconds.
 */
function TimeDigits({ text, ns }: { text: string; ns: boolean }) {
  return (
    <span className="w-[29ch] shrink-0" data-time>
      {ns ? (
        <>
          {text.slice(0, -6)}
          <span className="opacity-50" data-ns>
            {text.slice(-6)}
          </span>
        </>
      ) : (
        text
      )}
    </span>
  );
}

/** Numbers values in the order they are drawn, so that the keyboard can walk them. */
function slotter(focus: number | null) {
  let next = 0;
  return (key: string, n: number, children: ReactNode, className = '') => {
    const slot = next++;
    return (
      <span
        key={`${key}#${n}#${slot}`}
        data-path={key}
        data-nth={n}
        data-slot={slot}
        className={`${className} ${slot === focus ? 'rounded-sm outline outline-2 outline-accent' : ''}`}
      >
        {children}
      </span>
    );
  };
}

function rowClass(p: RowLook, layout: 'flex' | 'grid'): string {
  return [
    `${layout} w-full gap-2 border-l-2 px-2 font-mono text-xs hover:bg-panel`,
    p.compact ? 'py-0 leading-4' : 'py-0.5 leading-5',
    p.cursor ? 'border-accent bg-panel' : p.open ? 'border-fg bg-accent/10' : 'border-transparent',
  ].join(' ');
}

function Flags({ p }: { p: RowLook }) {
  return (
    <>
      {p.open ? <span className="sr-only">record open</span> : null}
      {p.fresh ? (
        <span className="shrink-0 rounded-sm border border-line px-0.5 text-[10px] leading-4" title="Added by live mode">
          new
        </span>
      ) : null}
    </>
  );
}

export const LineRow = memo(function LineRow(p: RowLook) {
  const { row } = p.lr;
  const service = serviceOf(p.lr);
  const message = messageFieldOf(row);
  const v = slotter(p.slot);
  const text = p.wrap ? 'line-clamp-3 whitespace-pre-wrap break-words' : 'truncate whitespace-nowrap';
  let body: ReactNode;
  if (message !== null) {
    // A map body's message leaf keeps its own path, so the value menu acts on that field.
    body = v(message.key, message.nth, <Marked value={clip(message.text, p.budget)} hl={p.hl && searches(p.hl, message.key) ? p.hl : null} />);
  } else {
    const { shown, more } = pairsWithin(pairsOf(row), p.budget);
    const seen = new Map<string, number>();
    body = (
      <>
        {shown.map(([k, val]) => {
          const n = seen.get(k) ?? 0;
          seen.set(k, n + 1);
          return v(
            k,
            n,
            <>
              <span className="text-muted" title={k}>
                {shortName(k)}=
              </span>
              <Marked value={clip(val, p.budget)} hl={p.hl && searches(p.hl, k) ? p.hl : null} />{' '}
            </>,
          );
        })}
        {more > 0 ? <span className="text-muted">{`+${more}`}</span> : null}
      </>
    );
  }
  return (
    <div className={rowClass(p, 'flex')} data-cursor={p.cursor || undefined} data-open={p.open || undefined}>
      <TimeCell lr={p.lr} zone={p.zone} precision={p.precision} />
      {v('level', 0, <LevelMark level={row.level} />, 'shrink-0')}
      {v(
        SERVICE_KEY,
        0,
        service === null ? <span className="italic text-muted">(no service)</span> : <Marked value={service} hl={p.hl?.scope === 'all' ? p.hl : null} />,
        'w-32 shrink-0 truncate',
      )}
      <span className={`min-w-0 flex-1 ${text}`}>{body}</span>
      <Flags p={p} />
    </div>
  );
});

export const TIME_COL = '17rem';

export function columnTemplate(cols: readonly string[]): string {
  return [TIME_COL, ...cols.map((c) => (c === 'body' ? 'minmax(20rem, 1fr)' : c === 'level' ? '7rem' : 'minmax(8rem, 16rem)'))].join(' ');
}

export const TableRow = memo(function TableRow(p: RowLook & { cols: readonly string[] }) {
  const v = slotter(p.slot);
  const text = p.wrap ? 'line-clamp-3 whitespace-pre-wrap break-words' : 'truncate whitespace-nowrap';
  return (
    <div className={rowClass(p, 'grid')} style={{ gridTemplateColumns: columnTemplate(p.cols) }} data-cursor={p.cursor || undefined} data-open={p.open || undefined}>
      <span className="flex min-w-0 items-baseline gap-1">
        <TimeCell lr={p.lr} zone={p.zone} precision={p.precision} />
        <Flags p={p} />
      </span>
      {p.cols.map((c) => {
        const values = valuesOrNone(p.lr, c);
        const hl = p.hl && searches(p.hl, c) ? p.hl : null;
        return (
          <span key={c} className={`min-w-0 ${text}`}>
            {values.map((val, n) =>
              v(
                c,
                n,
                val === null ? (
                  <span className="italic text-muted">no value</span>
                ) : c === 'level' ? (
                  <LevelMark level={p.lr.row.level} withName />
                ) : (
                  <Marked value={clip(val, 400)} hl={hl} />
                ),
                values.length > 1 ? 'mr-1 rounded-sm border border-line px-0.5' : '',
              ),
            )}
          </span>
        );
      })}
    </div>
  );
});

export function TableHeader({ cols, defaults, onRemove }: { cols: readonly string[]; defaults: boolean; onRemove: (c: string) => void }) {
  return (
    <div
      className="sticky top-0 z-[1] grid h-7 items-center gap-2 border-b border-line bg-bg px-2 pl-[calc(0.5rem+2px)] text-xs font-medium"
      style={{ gridTemplateColumns: columnTemplate(cols) }}
      role="row"
    >
      <span role="columnheader">time</span>
      {cols.map((c) => (
        <span key={c} role="columnheader" className="flex min-w-0 items-center gap-1" title={c}>
          <FieldMark path={c} />
          <Truncate text={shortName(c)} from="start" inControl tip={false} className="flex-1" />
          {defaults ? null : (
            <button type="button" className="px-0.5 text-muted hover:text-fg" aria-label={`Remove the column ${shortName(c)}`} onClick={() => onRemove(c)}>
              ×
            </button>
          )}
        </span>
      ))}
    </div>
  );
}
