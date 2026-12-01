// Similar lines (design 3.11, inventory U44): the loaded rows grouped by pattern, each with its count and
// share among the N loaded rows, the levels and services seen, an example, and its first and last time.
// A click on a pattern shows its rows, within the loaded ones. A view only: it never adds a condition.

import { useVirtualizer } from '@tanstack/react-virtual';
import { useDeferredValue, useMemo, useRef, useState } from 'react';
import { parseNanos } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { ValueMenu } from '../../components/ValueMenu';
import { num, plural } from '../../lib/coverage';
import type { Zone } from '../../lib/time';
import { openRecord } from '../../state/actions';
import { rowsStore, useLoadedRows, type LoadedRow } from '../../state/rows';
import { useAddress } from '../../state/store';
import { groupRows, PatternCache, serviceOf, type PatternGroup } from './group';

const SERVICE_KEY = 'resource.attributes.service.name';
const GROUP_PX = 76;
const ROW_PX = 24;
const LIST_PX = 320;
const SERVICES_SHOWN = 3;

export function percent(share: number): string {
  if (share > 0 && share < 0.001) return '<0.1%';
  return `${(share * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
}

/** The record's line: its text message, else its pairs. */
function lineOf(lr: LoadedRow): string {
  const row = lr.row;
  if (row.body !== undefined && row.body !== '') return row.body.split('\n', 1)[0]!.slice(0, 300);
  return row.fields
    .slice(0, 12)
    .map(([k, v]) => `${k.replace(/^(body|attributes)\./, '')}=${v}`)
    .join(' ')
    .slice(0, 300);
}

export function SimilarView({ onOpenRecord }: { onOpenRecord?: () => void }) {
  const loaded = useLoadedRows();
  // Grouping runs on a deferred copy, so that a publish of new rows never blocks typing or scrolling.
  const rows = useDeferredValue(loaded.rows);
  const stale = rows !== loaded.rows;
  // One cache per question: ids of another question are not worth keeping.
  const cache = useMemo(() => new PatternCache(), [loaded.key]); // eslint-disable-line react-hooks/exhaustive-deps
  const grouping = useMemo(() => groupRows(rows, cache), [rows, cache]);
  const [selected, setSelected] = useState<string | null>(null);
  const { zone } = useAddress();
  const chosen = selected === null ? null : (grouping.groups.find((g) => g.pattern === selected) ?? null);
  const n = grouping.total;

  return (
    <div className="flex flex-col gap-2 text-sm" data-testid="similar" data-stale={stale}>
      <p className="text-xs text-muted" data-testid="similar-summary">
        {n === 0
          ? 'No rows are loaded. Similar lines groups the rows the list holds.'
          : `${plural(grouping.groups.length, 'pattern')} among the ${num(n)} loaded rows${stale ? ' (updating…)' : ''}.`}{' '}
        Each message&apos;s first line, with numbers, ids, addresses, times, quoted text and long tokens replaced by
        placeholders; a record without a text message by the names of its fields. A view only: it changes no condition.
      </p>
      {n > 0 ? <GroupList groups={grouping.groups} total={n} zone={zone} selected={selected} onSelect={setSelected} /> : null}
      {chosen ? <GroupRows group={chosen} total={n} zone={zone} onOpenRecord={onOpenRecord} onClose={() => setSelected(null)} /> : null}
    </div>
  );
}

function GroupList({
  groups,
  total,
  zone,
  selected,
  onSelect,
}: {
  groups: PatternGroup[];
  total: number;
  zone: Zone;
  selected: string | null;
  onSelect: (p: string | null) => void;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // The lab does not run the React Compiler, so its warning about memoizing this hook does not apply.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: groups.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => GROUP_PX,
    overscan: 6,
    initialRect: { width: 600, height: LIST_PX },
  });
  return (
    <div
      ref={parentRef}
      className="overflow-auto rounded border border-line"
      style={{ height: Math.min(LIST_PX, groups.length * GROUP_PX) }}
      role="list"
      aria-label={`Patterns among the ${num(total)} loaded rows`}
      data-testid="similar-groups"
    >
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((vi) => {
          const g = groups[vi.index]!;
          return (
            <div
              key={g.pattern}
              role="listitem"
              className={`absolute left-0 top-0 w-full border-b border-line px-2 py-1 ${g.pattern === selected ? 'bg-bg' : ''}`}
              style={{ height: vi.size, transform: `translateY(${vi.start}px)` }}
              data-testid="similar-group"
            >
              <GroupLine group={g} total={total} zone={zone} selected={g.pattern === selected} onSelect={onSelect} />
            </div>
          );
        })}
      </div>
    </div>
  );
}

function GroupLine({
  group: g,
  total,
  zone,
  selected,
  onSelect,
}: {
  group: PatternGroup;
  total: number;
  zone: Zone;
  selected: boolean;
  onSelect: (p: string | null) => void;
}) {
  const more = g.services.length - SERVICES_SHOWN;
  return (
    <div className="flex h-full min-w-0 flex-col justify-center gap-0.5 text-xs">
      <div className="flex min-w-0 items-center gap-2">
        <span className="tabular-nums font-semibold" title={`${num(g.count)} of the ${num(total)} loaded rows`}>
          {num(g.count)} <span className="font-normal text-muted">({percent(g.share)} of the loaded rows)</span>
        </span>
        <span className="flex items-center gap-0.5" aria-label="Levels seen">
          {g.levels.map((l) => (
            <ValueMenu key={l ?? 'none'} fieldKey="level" value={l} fieldActions={false}>
              <button type="button" className="rounded">
                <LevelMark level={l} />
              </button>
            </ValueMenu>
          ))}
        </span>
        <span className="flex min-w-0 items-center gap-1 truncate text-muted" aria-label="Services seen">
          {g.services.slice(0, SERVICES_SHOWN).map(([s, c]) => (
            <ValueMenu key={s ?? '\0'} fieldKey={SERVICE_KEY} value={s} fieldActions={false}>
              <button type="button" className="truncate rounded hover:underline" title={`${num(c)} rows`}>
                {s ?? <em>no service name</em>}
              </button>
            </ValueMenu>
          ))}
          {more > 0 ? <span>+{num(more)} more</span> : null}
        </span>
      </div>
      <button
        type="button"
        aria-expanded={selected}
        className="truncate text-left font-mono hover:underline focus-visible:outline-2 focus-visible:outline-accent"
        title={g.pattern}
        onClick={() => onSelect(selected ? null : g.pattern)}
        data-testid="similar-pattern"
      >
        {g.pattern}
      </button>
      <div className="flex min-w-0 items-center gap-2 text-muted">
        <span className="min-w-0 flex-1 truncate" title={lineOf(g.example)}>
          e.g. {lineOf(g.example)}
        </span>
        <span className="shrink-0">
          <TimeText ns={g.first} zone={zone} showZone={false} /> – <TimeText ns={g.last} zone={zone} />
        </span>
      </div>
    </div>
  );
}

function GroupRows({
  group,
  total,
  zone,
  onOpenRecord,
  onClose,
}: {
  group: PatternGroup;
  total: number;
  zone: Zone;
  onOpenRecord: (() => void) | undefined;
  onClose: () => void;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: group.ids.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_PX,
    overscan: 12,
    initialRect: { width: 600, height: LIST_PX },
  });
  const store = rowsStore();
  return (
    <section className="flex flex-col gap-1" aria-label="Rows of the pattern" data-testid="similar-rows">
      <div className="flex items-center gap-2 text-xs">
        <span className="font-semibold">
          {plural(group.ids.length, 'row')} of the {num(total)} loaded rows
        </span>
        <span className="min-w-0 flex-1 truncate font-mono text-muted" title={group.pattern}>
          {group.pattern}
        </span>
        <button type="button" className="rounded border border-line px-1" onClick={onClose}>
          Close
        </button>
      </div>
      <div ref={parentRef} className="overflow-auto rounded border border-line" style={{ height: Math.min(LIST_PX, group.ids.length * ROW_PX) }} role="list">
        <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
          {virtualizer.getVirtualItems().map((vi) => {
            const id = group.ids[vi.index]!;
            const lr = store.rowById(id);
            return (
              <div key={id} role="listitem" className="absolute left-0 top-0 w-full" style={{ height: vi.size, transform: `translateY(${vi.start}px)` }}>
                {lr ? (
                  <button
                    type="button"
                    className="flex h-full w-full items-center gap-2 px-1 text-left text-xs hover:bg-bg focus-visible:outline-2 focus-visible:outline-accent"
                    onClick={() => {
                      openRecord(id);
                      onOpenRecord?.();
                    }}
                    data-testid="similar-row"
                  >
                    <TimeText ns={parseNanos(lr.row.t)} zone={zone} showZone={false} />
                    <LevelMark level={lr.row.level} />
                    <span className="w-28 shrink-0 truncate text-muted">{serviceOf(lr) ?? 'no service name'}</span>
                    <span className="min-w-0 flex-1 truncate">{lineOf(lr)}</span>
                  </button>
                ) : (
                  <span className="px-1 text-xs text-muted">no longer loaded</span>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </section>
  );
}
