// Similar lines (design 3.11, inventory U44): a view over the list (the `listview` slot, `lv=similar`) that
// groups the loaded lines by pattern, each with its count and share among the N lines, the levels and
// services seen, an example, and its first and last time. The sample is the list's lines, and more on
// request up to the list's bound. A pattern's lines can be opened one by one, or shown in the list by a
// condition on the message when the pattern has fixed words.

import { useVirtualizer } from '@tanstack/react-virtual';
import { useDeferredValue, useEffect, useMemo, useRef, useState } from 'react';
import { parseNanos, type Condition } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { ValueMenu } from '../../components/ValueMenu';
import { num, plural } from '../../lib/coverage';
import { messageFieldOf, messageText, SERVICE_KEY, serviceOf } from '../../lib/row';
import { shortName } from '../../lib/fieldpath';
import type { Zone } from '../../lib/time';
import { closeListViewAddingCondition, openListView, openRecord } from '../../state/actions';
import { notify } from '../../state/announce';
import { useQuery } from '../../state/query';
import type { LoadedRow } from '../../state/rows';
import { useAddressParams } from '../../state/store';
import { linesCondition, replacedCondition } from './actions';
import { groupingNote, groupRows, PatternCache, type PatternGroup } from './group';
import { fixedText } from './pattern';
import { MAX_SAMPLE, useSample, type Sample } from './sample';

const GROUP_PX = 76;
const ROW_PX = 24;
const SERVICES_SHOWN = 3;
/** Lines asked by one "load more". */
export const MORE = 1000;

export function percent(share: number): string {
  if (share > 0 && share < 0.001) return '<0.1%';
  return `${(share * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
}

/** The record's line: its message's first line, else its pairs. */
function lineOf(lr: LoadedRow): string {
  return messageText(lr.row).split('\n', 1)[0]!.slice(0, 300);
}

export function SimilarView() {
  const query = useQuery();
  const { order, zone, w } = useAddressParams('order', 'zone', 'w');
  const sample = useSample(query, order);
  // Grouping runs on a deferred copy, so that more lines arriving never block typing or scrolling.
  const rows = useDeferredValue(sample.rows);
  const stale = rows !== sample.rows;
  // One cache per question: ids of another question are not worth keeping.
  const cache = useMemo(() => new PatternCache(), [query, order]); // eslint-disable-line react-hooks/exhaustive-deps
  const grouping = useMemo(() => groupRows(rows, cache), [rows, cache]);
  const note = groupingNote(grouping);
  const byId = useMemo(() => new Map(rows.map((r) => [r.row.id, r])), [rows]);
  const [selected, setSelected] = useState<string | null>(null);
  const chosen = selected === null ? null : (grouping.groups.find((g) => g.pattern === selected) ?? null);
  const n = grouping.total;

  // The view takes the focus when it opens, so that the keyboard starts in it.
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => box.current?.focus(), []);

  return (
    <div ref={box} tabIndex={-1} className="flex h-full min-h-0 flex-col gap-2 p-2 text-sm outline-none" data-testid="similar" data-stale={stale} aria-label="Similar lines">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <button type="button" className="rounded border border-line px-1.5" onClick={() => openListView(null)} data-testid="similar-back">
          ← Back to the list
        </button>
        <h2 className="font-semibold" data-testid="similar-title">
          {n === 0 ? 'Similar lines' : `Patterns among the ${num(n)} lines loaded`}
        </h2>
        {n > 0 ? (
          <span className="text-xs text-muted" data-testid="similar-summary">
            {plural(grouping.groups.length, 'pattern')}
            {stale ? ' (updating…)' : ''}
          </span>
        ) : null}
      </div>
      <SampleLine sample={sample} n={n} />
      <p className="text-xs text-muted">
        A pattern is a message&apos;s first line with its numbers, ids, addresses, times, quoted text and long tokens replaced by
        placeholders. The message is a text body, or the body&apos;s field named message, msg or text; a record without one is
        grouped by the names of its fields.
      </p>
      {note ? (
        <p className="text-xs" data-testid="similar-note">
          {note}
        </p>
      ) : null}
      {n > 0 ? <GroupList groups={grouping.groups} total={n} zone={zone} selected={selected} onSelect={setSelected} /> : null}
      {chosen ? (
        <GroupRows group={chosen} total={n} zone={zone} byId={byId} where={w} onClose={() => setSelected(null)} />
      ) : null}
    </div>
  );
}

/** How big the sample is, where it came from, and "load more" up to the list's bound. */
function SampleLine({ sample, n }: { sample: Sample; n: number }) {
  const s = sample.state;
  const left = MAX_SAMPLE - sample.rows.length;
  const waiting = s.kind === 'counting' && s.waiting !== null;
  let words: string;
  if (sample.loading) words = n === 0 ? 'Loading lines…' : 'Loading more lines…';
  else if (s.kind === 'failed') words = `Loading lines failed: ${s.message}`;
  else if (waiting) words = s.waiting === 'budget' ? 'Paused after 20 s of searching for more lines.' : 'Stopped.';
  else if (sample.all) words = n === 0 ? 'No lines match in the range.' : 'These are all the lines that match in the range.';
  else if (left <= 0) words = `That is the most the list holds (${num(MAX_SAMPLE)} lines).`;
  else words = sample.fromList > 0 && sample.fromList === sample.rows.length ? 'The lines the list had loaded.' : 'More lines give a better sample.';
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs" data-testid="similar-sample" data-state={s.kind}>
      <span className={s.kind === 'failed' ? 'text-red-700 dark:text-red-300' : 'text-muted'}>{words}</span>
      {sample.canMore && left > 0 ? (
        <button type="button" className="rounded border border-line px-1.5" onClick={() => sample.more(MORE)} data-testid="similar-more">
          Load {num(Math.min(MORE, left))} more lines
        </button>
      ) : null}
      {sample.loading ? (
        <button type="button" className="rounded border border-line px-1.5" onClick={sample.stop}>
          Stop
        </button>
      ) : null}
      {waiting ? (
        <button type="button" className="rounded border border-line px-1.5" onClick={sample.continue}>
          Continue
        </button>
      ) : null}
      {s.kind === 'failed' ? (
        <button type="button" className="rounded border border-line px-1.5" onClick={sample.retry}>
          Retry
        </button>
      ) : null}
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
    initialRect: { width: 600, height: 320 },
  });
  return (
    <div
      ref={parentRef}
      className="min-h-[8rem] flex-1 overflow-auto rounded border border-line"
      role="list"
      aria-label={`Patterns among the ${num(total)} lines loaded`}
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
        <span className="tabular-nums font-semibold" title={`${num(g.count)} of the ${num(total)} lines loaded`}>
          {num(g.count)} <span className="font-normal text-muted">({percent(g.share)} of the lines loaded)</span>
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
              <button type="button" className="truncate rounded hover:underline" title={`${plural(c, 'line')}`}>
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
        aria-label={`${g.pattern}: ${plural(g.count, 'line')}. ${selected ? 'Hide' : 'Show'} its lines`}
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

/** What "show these lines" does for a pattern, in words, or why it cannot. */
export function showWords(group: PatternGroup, where: readonly Condition[]): { condition: Condition | null; words: string } {
  const message = messageFieldOf(group.example.row);
  if (message === null) return { condition: null, words: 'These records have no message: no condition can pick a pattern of field names. Open the lines below one by one.' };
  const text = fixedText(group.pattern, message.text);
  if (text === null) return { condition: null, words: 'This pattern has no fixed words to search for. Open the lines below one by one.' };
  const name = shortName(message.key);
  const replaces = replacedCondition(where, message.key);
  const replaced = replaces && 'value' in replaces ? ` It replaces the condition “${name} contains ${replaces.value}”.` : '';
  return {
    condition: linesCondition(message.key, text),
    words: `Shows the lines of the range with the condition “${name} contains ${text}”: these, and any other line with those words.${replaced}`,
  };
}

function GroupRows({
  group,
  total,
  zone,
  byId,
  where,
  onClose,
}: {
  group: PatternGroup;
  total: number;
  zone: Zone;
  byId: ReadonlyMap<string, LoadedRow>;
  where: readonly Condition[];
  onClose: () => void;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: group.ids.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_PX,
    overscan: 12,
    initialRect: { width: 600, height: 240 },
  });
  const { condition, words } = showWords(group, where);
  return (
    <section className="flex max-h-[45%] min-h-0 shrink-0 flex-col gap-1" aria-label="Lines of the pattern" data-testid="similar-rows">
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <span className="font-semibold">
          {plural(group.ids.length, 'line')} of the {num(total)} lines loaded
        </span>
        <span className="min-w-0 flex-1 truncate font-mono text-muted" title={group.pattern}>
          {group.pattern}
        </span>
        <button
          type="button"
          className="rounded border border-line px-1.5 disabled:opacity-50"
          disabled={condition === null}
          onClick={() => {
            if (condition === null || !('value' in condition)) return;
            // Two `contains` conditions on one field cannot be combined: the pattern's text replaces the page's,
            // as the line under the button says.
            closeListViewAddingCondition(condition, 'replace');
            notify(`The list shows the lines whose ${shortName(condition.key)} contains “${condition.value}”.`);
          }}
          data-testid="similar-show"
        >
          Show these lines in the list
        </button>
        <button type="button" className="rounded border border-line px-1.5" onClick={onClose}>
          Close
        </button>
      </div>
      <p className="text-xs text-muted" data-testid="similar-show-words">
        {words}
      </p>
      <div ref={parentRef} className="min-h-0 overflow-auto rounded border border-line" style={{ height: Math.min(240, group.ids.length * ROW_PX) }} role="list">
        <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
          {virtualizer.getVirtualItems().map((vi) => {
            const id = group.ids[vi.index]!;
            const lr = byId.get(id);
            return (
              <div key={id} role="listitem" className="absolute left-0 top-0 w-full" style={{ height: vi.size, transform: `translateY(${vi.start}px)` }}>
                {lr ? (
                  <button
                    type="button"
                    className="flex h-full w-full items-center gap-2 px-1 text-left text-xs hover:bg-bg focus-visible:outline-2 focus-visible:outline-accent"
                    onClick={() => openRecord(id)}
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
