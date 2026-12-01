// All fields in the files of the range (design 3.4, 2.6): the shared `fields` answer, grouped by level,
// ordered by how many services carry each name, searched locally, drawn virtually so that tens of
// thousands of names stay usable. Mounted only while the section is shown: that is what asks.

import { useVirtualizer } from '@tanstack/react-virtual';
import { useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { FIELD_LEVEL_LOOK, type FieldLevel } from '../../lib/fieldpath';
import { useFieldNames } from '../../state/fieldnames';
import { useQuery } from '../../state/query';
import { FieldRow } from './FieldRow';
import { GROUP_TITLE, groupNames, num, plural, serviceScope, servicesWords, type ListItem } from './model';
import { PartStatus } from './PartStatus';
import type { PanelActions } from './actions';

const ROW_PX = 26;
const MAX_PX = 384;

export function AllFields({ term, actions }: { term: string; actions: PanelActions }) {
  const view = useFieldNames(true);
  const query = useQuery();
  const [collapsed, setCollapsed] = useState<ReadonlySet<FieldLevel>>(() => new Set());
  const t = term.trim();
  const names = useMemo(() => (t === '' ? view.names : view.search(t, Math.max(1, view.names.length))), [view, t]);
  const items = useMemo(() => groupNames(names, collapsed), [names, collapsed]);
  const scope = serviceScope(query.where);

  // The `fields` view says how much of the window it covered as a fraction, newest first.
  const window = { after: query.after, before: query.before };
  const span = window.before - window.after;
  const covered = view.parts > 0 ? { after: Math.round(window.before - view.coveredFraction * span), before: window.before } : null;

  const toggleGroup = (level: FieldLevel) =>
    setCollapsed((c) => {
      const n = new Set(c);
      if (n.has(level)) n.delete(level);
      else n.add(level);
      return n;
    });

  return (
    <div className="flex flex-col gap-1" data-testid="all-fields">
      <div className="text-xs text-muted" data-testid="all-fields-summary">
        {view.parts > 0 ? (
          <>
            {t === '' ? plural(view.names.length, 'field') : `${num(names.length)} of ${plural(view.names.length, 'field')} match`}{' '}
            in the files of {plural(view.services, 'service')}
            {scope ? ` (only the files of ${scope})` : ''}; ordered by how many services carry them.
          </>
        ) : null}
      </div>
      {view.truncated ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="names-truncated">
          More names exist than the {num(view.names.length)} listed: the list and its search may miss some.
        </div>
      ) : null}
      <PartStatus view={{ ...view, window, covered }} issueKey={null} verb="listed the fields of" testid="names-state" />
      {items.length > 0 ? (
        <VirtualNames items={items} services={view.services} actions={actions} onToggleGroup={toggleGroup} />
      ) : view.parts > 0 && t !== '' ? (
        <div className="text-xs text-muted">No field name contains “{t}”.</div>
      ) : null}
    </div>
  );
}

function VirtualNames({
  items,
  services,
  actions,
  onToggleGroup,
}: {
  items: ListItem[];
  services: number;
  actions: PanelActions;
  onToggleGroup: (level: FieldLevel) => void;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // The lab does not run the React Compiler, so its warning about memoizing this hook does not apply.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_PX,
    overscan: 12,
    // Lets the first paint (and a DOM emulation without layout) draw rows before the size is measured.
    initialRect: { width: 280, height: MAX_PX },
  });

  // The arrow keys move between rows, scrolling the list so that the next row exists to take the focus.
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp' && e.key !== 'Home' && e.key !== 'End') return;
    const from = (e.target as HTMLElement).closest('[data-row-index]') as HTMLElement | null;
    if (!from) return;
    const i = Number(from.dataset.rowIndex);
    const next =
      e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : Math.min(items.length - 1, Math.max(0, i + (e.key === 'ArrowDown' ? 1 : -1)));
    e.preventDefault();
    virtualizer.scrollToIndex(next);
    const focus = () => (parentRef.current?.querySelector(`[data-row-index="${next}"]`) as HTMLElement | null)?.focus();
    focus();
    requestAnimationFrame(focus);
  };

  const height = Math.min(MAX_PX, items.length * ROW_PX);
  return (
    <div
      ref={parentRef}
      className="overflow-auto rounded border border-line"
      style={{ height }}
      onKeyDown={onKeyDown}
      role="list"
      aria-label="All fields in the files of the range"
      data-testid="all-fields-list"
    >
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((vi) => {
          const item = items[vi.index]!;
          return (
            <div
              key={vi.key}
              role="listitem"
              className="absolute left-0 top-0 w-full px-1"
              style={{ height: vi.size, transform: `translateY(${vi.start}px)` }}
            >
              {item.kind === 'group' ? (
                <button
                  type="button"
                  data-row-index={vi.index}
                  aria-expanded={!item.collapsed}
                  onClick={() => onToggleGroup(item.level)}
                  className="flex h-full w-full items-center gap-1 text-left text-xs font-semibold hover:bg-bg focus-visible:outline-2 focus-visible:outline-accent"
                  title={FIELD_LEVEL_LOOK[item.level].name}
                >
                  <span aria-hidden className="w-3 text-center text-muted">
                    {item.collapsed ? '▸' : '▾'}
                  </span>
                  {GROUP_TITLE[item.level]} <span className="font-normal text-muted">· {num(item.count)}</span>
                </button>
              ) : (
                <div className="flex h-full items-center">
                  <FieldRow
                    path={item.field.key}
                    index={vi.index}
                    open={actions.isOpen(item.field.key)}
                    pinned={actions.isPinned(item.field.key)}
                    onToggleOpen={() => actions.toggleOpen(item.field.key)}
                    onTogglePin={() => actions.togglePin(item.field.key)}
                    info={
                      <>
                        <span aria-hidden>
                          {num(item.field.services)}/{num(services)}
                        </span>
                        <span className="sr-only">{servicesWords(item.field.services, services)}</span>
                      </>
                    }
                    infoTitle={servicesWords(item.field.services, services)}
                  />
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
