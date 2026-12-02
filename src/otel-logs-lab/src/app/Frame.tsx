// The layout of design 3: the bar of time and actions, the query bar, the chart, then the fields, the
// list and the record. Each region is a named slot that features fill (see `slots.ts`); an empty slot
// shows the foundation's own placeholder, which proves the plumbing end to end.

import { useLayoutEffect, useState, type ComponentType } from 'react';
import { addressStore, useAddressState } from '../state/store';
import { Dialog, DialogContent, DialogTrigger } from '../components/ui/Dialog';
import { Popover, PopoverContent, PopoverTrigger } from '../components/ui/Popover';
import { ResizeHandle } from '../components/ui/ResizeHandle';
import { Tooltip } from '../components/ui/Tooltip';
import { PANEL_BOUNDS, useFieldsDrawer, useNarrow, usePanelWidth, type Region } from '../state/frame';
import { contributions, type SlotName } from './slots';
import { useTheme, useThemeChoice, type ThemeChoice } from './theme';
import { NothingPlaceholder } from './placeholders/NothingPlaceholder';
import { DevPanel } from './DevPanel';
import { BarPlaceholder } from './placeholders/BarPlaceholder';
import { QueryPlaceholder } from './placeholders/QueryPlaceholder';
import { ChartPlaceholder } from './placeholders/ChartPlaceholder';
import { FieldsPlaceholder } from './placeholders/FieldsPlaceholder';
import { ListPlaceholder } from './placeholders/ListPlaceholder';
import { RecordPlaceholder } from './placeholders/RecordPlaceholder';
import { ServicesPlaceholder } from './placeholders/ServicesPlaceholder';
import { useOwnParams } from '../state/store';
import { useListViewShown } from '../state/keys';

const PLACEHOLDERS: Record<SlotName, ComponentType> = {
  bar: BarPlaceholder,
  query: QueryPlaceholder,
  chart: ChartPlaceholder,
  fields: FieldsPlaceholder,
  list: ListPlaceholder,
  record: RecordPlaceholder,
  services: ServicesPlaceholder,
  tools: NothingPlaceholder,
  live: NothingPlaceholder,
  notice: NothingPlaceholder,
  listview: NothingPlaceholder,
};

/** A region's container: a focus target with a name (`focusRegion` in `state/frame.ts`). */
const region = (name: Region, label: string) => ({ 'data-region': name, tabIndex: -1, 'aria-label': label });

const THEME_NEXT: Record<ThemeChoice, ThemeChoice> = { system: 'light', light: 'dark', dark: 'system' };
const THEME_WORD: Record<ThemeChoice, string> = { system: 'as the system', light: 'light', dark: 'dark' };
const THEME_ICON: Record<ThemeChoice, string> = { system: '◐', light: '☀', dark: '☾' };

const FILLED = contributions();

function Slot({ name, probe }: { name: SlotName; probe: boolean }) {
  const filled = FILLED[name];
  if (probe || filled.length === 0) {
    const P = PLACEHOLDERS[name];
    return <P />;
  }
  return (
    <>
      {filled.map(({ Component }, i) => (
        <Component key={i} />
      ))}
    </>
  );
}

/** The colours: an icon button apart from the views, its words on hover and for screen readers. */
function ColoursButton() {
  useTheme();
  const [choice, setChoice] = useThemeChoice();
  const narrow = useNarrow();
  const words = `Colours: ${THEME_WORD[choice]}. Click for ${THEME_WORD[THEME_NEXT[choice]]}.`;
  return (
    <Tooltip content={words}>
      <button
        type="button"
        className={`flex h-7 shrink-0 items-center justify-center gap-1 rounded border border-line ${narrow ? 'w-7' : 'px-1.5'}`}
        aria-label={words}
        data-testid="colours"
        onClick={() => setChoice(THEME_NEXT[choice])}
      >
        <span aria-hidden>{THEME_ICON[choice]}</span>
        {/* A word beside the sign where the bar has room; narrow windows keep the sign alone. */}
        {narrow ? null : (
          <span aria-hidden className="text-xs">
            Colours
          </span>
        )}
      </button>
    </Tooltip>
  );
}

/**
 * While `hold`, the tallest height the element has had (0 otherwise): a notice that goes leaves its place, so
 * that what is below (an open record) does not move under the reader.
 */
function useHeldHeight(hold: boolean): [(el: HTMLElement | null) => void, number] {
  const [el, setEl] = useState<HTMLElement | null>(null);
  const [held, setHeld] = useState(0);
  useLayoutEffect(() => {
    if (!el || !hold || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver((entries) => {
      const height = entries[0]?.contentRect.height ?? 0;
      setHeld((prev) => Math.max(prev, height));
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
      setHeld(0);
    };
  }, [el, hold]);
  return [setEl, hold ? held : 0];
}

/** On narrow windows the tools are one menu button. */
function ToolsMenu({ probe }: { probe: boolean }) {
  if (FILLED.tools.length === 0 && !probe) return null;
  return (
    <Popover>
      <PopoverTrigger type="button" aria-label="Tools" className="flex h-7 w-7 shrink-0 items-center justify-center rounded border border-line">
        <span aria-hidden>⋯</span>
      </PopoverTrigger>
      <PopoverContent label="Tools">
        <div className="flex flex-col items-stretch gap-1" data-slot="tools">
          <Slot name="tools" probe={probe} />
        </div>
      </PopoverContent>
    </Popover>
  );
}

/** A fixed area of the bar: one row, never wrapping; what does not fit is cut, not moved to a new row. */
// Its children keep their width (they do not squeeze into each other); the area cuts at its end.
const area = 'flex h-full min-w-0 flex-nowrap items-center gap-2 overflow-hidden [&>*]:shrink-0';

export function Frame() {
  const { address, problems } = useAddressState();
  const probe = address.probe;
  const narrow = useNarrow();
  const [drawerOpen, setDrawerOpen] = useFieldsDrawer();
  const [fieldsWidth, setFieldsWidth] = usePanelWidth('fields');
  const [recordWidth, setRecordWidth] = usePanelWidth('record');
  const recordOpen = address.rec !== null;
  const [frame, setFrame] = useOwnParams('frame');
  const services = frame.main === 'services';
  const listView = frame.lv === null || probe ? null : (FILLED.listview.find((c) => c.view === frame.lv) ?? null);
  useListViewShown(listView !== null && !services);
  const [noticeRef, noticeHeld] = useHeldHeight(recordOpen && !services);

  return (
    // The page never scrolls as a whole: only its regions do (`overflow: clip` here and on the root).
    <div className="relative flex h-full flex-col overflow-clip text-sm" data-testid="frame" data-narrow={narrow}>
      <header className="flex h-11 shrink-0 flex-nowrap items-center gap-3 border-b border-line bg-panel px-3" data-testid="bar">
        <div className={`${area} flex-1 outline-none`} data-slot="bar" {...region('bar', 'Time and actions')}>
          <Slot name="bar" probe={probe} />
        </div>
        <div className={`${area} shrink-0`} data-slot="live">
          <Slot name="live" probe={probe} />
        </div>
        {narrow ? (
          <ToolsMenu probe={probe} />
        ) : (
          <div className={`${area} shrink-0`} data-slot="tools">
            <Slot name="tools" probe={probe} />
          </div>
        )}
        <div className="flex shrink-0 overflow-hidden rounded border border-line" role="group" aria-label="View">
          {(['logs', 'services'] as const).map((m) => (
            <button
              key={m}
              type="button"
              aria-pressed={frame.main === m}
              className={`px-2 py-0.5 ${frame.main === m ? 'bg-accent text-accent-fg' : ''}`}
              onClick={() => setFrame({ main: m })}
            >
              {m === 'logs' ? 'Logs' : 'Services'}
            </button>
          ))}
        </div>
        {narrow && !services ? (
          <Dialog open={drawerOpen} onOpenChange={setDrawerOpen}>
            <DialogTrigger className="shrink-0 rounded border border-line px-2 py-0.5">Fields</DialogTrigger>
            <DialogContent title="Fields" side="left">
              <div data-slot="fields" className="outline-none" {...region('fields', 'Fields')}>
                <Slot name="fields" probe={probe} />
              </div>
            </DialogContent>
          </Dialog>
        ) : null}
        <ColoursButton />
      </header>

      {problems.length > 0 ? (
        <div role="status" className="flex shrink-0 items-start gap-2 border-b border-amber-400 bg-amber-50 px-3 py-1 text-amber-900 dark:bg-amber-950 dark:text-amber-100" data-testid="address-problems">
          <span className="flex-1">Parts of the address could not be read and were left at their defaults: {problems.join('; ')}</span>
          <button type="button" className="rounded border border-amber-400 px-1.5" onClick={() => addressStore().dismissProblems()}>
            Dismiss
          </button>
        </div>
      ) : null}

      <div className="shrink-0 border-b border-line px-3 py-2 outline-none" data-slot="query" {...region('query', 'Query')}>
        <Slot name="query" probe={probe} />
      </div>
      <div className="shrink-0 outline-none" style={noticeHeld > 0 ? { minHeight: `${noticeHeld}px` } : undefined} data-slot="notice" {...region('notice', 'Notices')}>
        <div ref={noticeRef}>
          <Slot name="notice" probe={probe} />
        </div>
      </div>
      {services ? (
        <main className="relative min-h-0 flex-1 overflow-auto outline-none" data-slot="services" {...region('services', 'Services')}>
          <Slot name="services" probe={probe} />
        </main>
      ) : (
        <>
          <div className="shrink-0 border-b border-line px-3 py-2 outline-none" data-slot="chart" {...region('chart', 'Chart')}>
            <Slot name="chart" probe={probe} />
          </div>

          <main className="relative flex min-h-0 flex-1 overflow-clip">
            {!narrow ? (
              <>
                <aside
                  className="relative shrink-0 overflow-auto border-r border-line p-2 outline-none"
                  style={{ width: fieldsWidth }}
                  data-slot="fields"
                  {...region('fields', 'Fields')}
                >
                  <Slot name="fields" probe={probe} />
                </aside>
                <ResizeHandle label="Width of the fields panel" width={fieldsWidth} {...PANEL_BOUNDS.fields} onWidth={setFieldsWidth} side="left" />
              </>
            ) : null}
            <section className="relative min-w-0 flex-1 overflow-auto outline-none" data-slot="list" {...region('list', 'List')}>
              {/* Under a view the list stays mounted, so that its rows, its place and the store of loaded rows
                  are there when the view closes; hidden, it is not painted, not reachable by Tab and not read. */}
              <div className={`h-full ${listView ? 'invisible' : ''}`} data-list-hidden={listView ? 'true' : undefined} inert={listView ? true : undefined}>
                <Slot name="list" probe={probe} />
              </div>
              {listView ? (
                <div className="absolute inset-0 overflow-auto" data-slot="listview" data-view={listView.view}>
                  <listView.Component />
                </div>
              ) : null}
              {narrow && recordOpen ? (
                <div className="absolute inset-0 z-10 overflow-auto bg-panel p-2 outline-none" data-slot="record" {...region('record', 'Record')}>
                  <Slot name="record" probe={probe} />
                </div>
              ) : null}
            </section>
            {!narrow && recordOpen ? (
              <>
                <ResizeHandle label="Width of the record panel" width={recordWidth} {...PANEL_BOUNDS.record} onWidth={setRecordWidth} side="right" />
                <aside
                  className="relative shrink-0 overflow-auto border-l border-line bg-panel p-2 outline-none"
                  style={{ width: recordWidth, maxWidth: '70%' }}
                  data-slot="record"
                  {...region('record', 'Record')}
                >
                  <Slot name="record" probe={probe} />
                </aside>
              </>
            ) : null}
          </main>
        </>
      )}

      {import.meta.env.DEV ? <DevPanel /> : null}
    </div>
  );
}
