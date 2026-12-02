// All fields in the files of the range (design 3.4, 2.6): the shared `fields` answer, grouped by level,
// ordered by how many services carry each name, searched locally, drawn virtually so that tens of
// thousands of names stay usable. Mounted only while the section is shown: that is what asks.
//
// The list scrolls with the panel (one scroll area): the virtualizer uses the panel's scroller, offset by
// where the list starts in it.

import { useVirtualizer } from '@tanstack/react-virtual';
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { num, plural } from '../../lib/coverage';
import { FIELD_LEVEL_LOOK, type FieldLevel } from '../../lib/fieldpath';
import { NAMES_LIMIT, SEARCH_LIMIT, searchNames, useFieldNameSearch, useFieldNames, type FieldName } from '../../state/fieldnames';
import { useQuery } from '../../state/query';
import { FieldRow } from './FieldRow';
import { FIELD_NOTES, GROUP_TITLE, groupNames, serviceScope, servicesInfo, type ListItem } from './model';
import { OpenedValues } from './OpenedValues';
import { PartStatus } from './PartStatus';
import { ServicesMark } from './ServicesMark';
import { SUGGEST_DEBOUNCE_MS, useDebounced } from './Uncountable';
import type { PanelActions } from './actions';

const ROW_PX = 26;

export function AllFields({
  term,
  actions,
  hidden,
  openHere,
}: {
  term: string;
  actions: PanelActions;
  /** Fields listed above (the pinned ones): not repeated here. */
  hidden: ReadonlySet<string>;
  /** Opened fields whose values show in this list. */
  openHere: ReadonlySet<string>;
}) {
  const view = useFieldNames(true);
  const query = useQuery();
  const [collapsed, setCollapsed] = useState<ReadonlySet<FieldLevel>>(() => new Set());
  const t = term.trim();
  // When the shared answer does not hold every name, a typed term also asks the plugin, which matches it
  // against every name of the files of the range.
  const askedTerm = useDebounced(t, SUGGEST_DEBOUNCE_MS);
  const asked = useFieldNameSearch(askedTerm, view.truncated);
  const matched = useMemo((): readonly FieldName[] => {
    if (t === '') return view.names;
    const local = view.search(t, Math.max(1, view.names.length));
    if (asked.fields.length === 0) return local;
    const seen = new Set(local.map((n) => n.key));
    const extra = asked.fields.filter((f) => !seen.has(f.key));
    return extra.length === 0 ? local : searchNames([...local, ...extra], t, local.length + extra.length);
  }, [view, t, asked.fields]);
  const names = useMemo(() => matched.filter((n) => !hidden.has(n.key)), [matched, hidden]);
  const asking = askedTerm !== t || asked.state.kind === 'loading' || asked.state.kind === 'counting';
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
            {t === '' ? plural(view.names.length, 'field') : `${plural(matched.length, 'field')} match “${t}”`}{' '}
            in the files of {plural(view.services, 'service')}
            {scope ? ` (only the files of ${scope})` : ''}; ordered by how many services carry them.
            {hidden.size > 0 ? ' Pinned fields are listed above.' : ''}
          </>
        ) : null}
      </div>
      {view.truncated ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="names-truncated">
          {t === ''
            ? `Not every name is listed: some files hold more names than one answer gives (${num(NAMES_LIMIT)}), or names too long to list. Type part of a name above to search them all.`
            : asking
              ? `Searching every name for “${t}”…`
              : asked.state.kind === 'failed'
                ? `Only the listed names were searched: ${asked.state.message}`
                : asked.truncated
                  ? `Not every name that contains “${t}” is listed: more than ${num(SEARCH_LIMIT)} match (type more of the name), or a name is longer than 1,024 bytes, which is never listed.`
                  : `Every name was searched for “${t}”.`}
        </div>
      ) : null}
      <PartStatus view={{ ...view, window, covered }} issueKey={null} verb="listed the fields of" scope="names" quietWhenDone={view.truncated} testid="names-state" />
      {items.length > 0 ? (
        <VirtualNames items={items} services={view.services} actions={actions} openHere={openHere} onToggleGroup={toggleGroup} />
      ) : view.parts > 0 && t !== '' ? (
        <div className="text-xs text-muted">No other field name contains “{t}”.</div>
      ) : null}
    </div>
  );
}

/** The nearest ancestor that scrolls vertically: the panel (or the drawer) the list lives in. */
function scrollParentOf(el: HTMLElement): HTMLElement {
  for (let p = el.parentElement; p; p = p.parentElement) {
    const o = getComputedStyle(p).overflowY;
    if (o === 'auto' || o === 'scroll') return p;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}

function VirtualNames({
  items,
  services,
  actions,
  openHere,
  onToggleGroup,
}: {
  items: ListItem[];
  services: number;
  actions: PanelActions;
  openHere: ReadonlySet<string>;
  onToggleGroup: (level: FieldLevel) => void;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const [scroller, setScroller] = useState<HTMLElement | null>(null);
  const [margin, setMargin] = useState(0);
  const attach = useCallback((el: HTMLDivElement | null) => {
    listRef.current = el;
    setScroller(el ? scrollParentOf(el) : null);
  }, []);

  // Where the list starts inside the scroller moves when the sections above it change height.
  useEffect(() => {
    const el = listRef.current;
    if (!scroller || !el) return;
    const measure = () => setMargin(Math.round(el.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop));
    const frame = requestAnimationFrame(measure);
    if (typeof ResizeObserver === 'undefined') return () => cancelAnimationFrame(frame);
    const ro = new ResizeObserver(measure);
    ro.observe(scroller);
    const panel = el.closest('[data-testid="fields-panel"]');
    if (panel) ro.observe(panel);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
    };
  }, [scroller]);

  // The lab does not run the React Compiler, so its warning about memoizing this hook does not apply.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scroller,
    estimateSize: (i) => {
      const it = items[i];
      return it?.kind === 'field' && FIELD_NOTES[it.field.key] ? ROW_PX + 16 : ROW_PX;
    },
    scrollMargin: margin,
    overscan: 12,
    // Lets the first paint (and a DOM emulation without layout) draw rows before the size is measured.
    initialRect: { width: 280, height: 600 },
  });

  // The arrow keys move between rows, scrolling the panel so that the next row exists to take the focus.
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp' && e.key !== 'Home' && e.key !== 'End') return;
    const from = (e.target as HTMLElement).closest('[data-row-index]') as HTMLElement | null;
    if (!from) return;
    const i = Number(from.dataset.rowIndex);
    const next =
      e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : Math.min(items.length - 1, Math.max(0, i + (e.key === 'ArrowDown' ? 1 : -1)));
    e.preventDefault();
    virtualizer.scrollToIndex(next);
    const focus = () => (listRef.current?.querySelector(`[data-row-index="${next}"]`) as HTMLElement | null)?.focus();
    focus();
    requestAnimationFrame(focus);
  };

  return (
    <div ref={attach} onKeyDown={onKeyDown} role="list" aria-label="All fields in the files of the range" data-testid="all-fields-list">
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((vi) => {
          const item = items[vi.index]!;
          const variable = item.kind === 'field' && (openHere.has(item.field.key) || FIELD_NOTES[item.field.key] !== undefined);
          return (
            <div
              key={vi.key}
              role="listitem"
              data-index={vi.index}
              ref={variable ? virtualizer.measureElement : undefined}
              className="absolute left-0 top-0 w-full"
              style={{ ...(variable ? {} : { height: vi.size }), transform: `translateY(${vi.start - virtualizer.options.scrollMargin}px)` }}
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
                <NameRow field={item.field} index={vi.index} services={services} actions={actions} open={openHere.has(item.field.key)} />
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

function NameRow({
  field,
  index,
  services,
  actions,
  open,
}: {
  field: { key: string; services: number };
  index: number;
  services: number;
  actions: PanelActions;
  open: boolean;
}) {
  const info = servicesInfo(field.key, field.services, services);
  return (
    <div className="flex min-h-full flex-col justify-center">
      <FieldRow
        path={field.key}
        index={index}
        open={actions.isOpen(field.key)}
        pinned={actions.isPinned(field.key)}
        onToggleOpen={() => actions.toggleOpen(field.key, 'all')}
        onTogglePin={() => actions.togglePin(field.key)}
        info={<ServicesMark fieldKey={field.key} short={info.short} long={info.long} every={field.services >= services} />}
      />
      {open ? <OpenedValues fieldKey={field.key} /> : null}
    </div>
  );
}
