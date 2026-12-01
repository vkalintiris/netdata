// The layout of design 3: the bar of time and actions, the query bar, the chart, then the fields, the
// list and the record. Each region is a named slot that features fill (see `slots.ts`); an empty slot
// shows the foundation's own placeholder, which proves the plumbing end to end.

import type { ComponentType } from 'react';
import { addressStore, useAddressState } from '../state/store';
import { Dialog, DialogContent, DialogTrigger } from '../components/ui/Dialog';
import { useFieldsDrawer, type Region } from '../state/frame';
import { contributions, type SlotName } from './slots';
import { useNarrow, useTheme, useThemeChoice, type ThemeChoice } from './theme';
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

const PLACEHOLDERS: Record<SlotName, ComponentType> = {
  bar: BarPlaceholder,
  query: QueryPlaceholder,
  chart: ChartPlaceholder,
  fields: FieldsPlaceholder,
  list: ListPlaceholder,
  record: RecordPlaceholder,
  services: ServicesPlaceholder,
  tools: NothingPlaceholder,
  notice: NothingPlaceholder,
  listview: NothingPlaceholder,
};

/** A region's container: a focus target with a name (`focusRegion` in `state/frame.ts`). */
const region = (name: Region, label: string) => ({ 'data-region': name, tabIndex: -1, 'aria-label': label });

const THEME_NEXT: Record<ThemeChoice, ThemeChoice> = { system: 'light', light: 'dark', dark: 'system' };
const THEME_WORD: Record<ThemeChoice, string> = { system: 'System', light: 'Light', dark: 'Dark' };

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

export function Frame() {
  const { address, problems } = useAddressState();
  const probe = address.probe;
  const narrow = useNarrow();
  useTheme();
  const [choice, setChoice] = useThemeChoice();
  const [drawerOpen, setDrawerOpen] = useFieldsDrawer();
  const recordOpen = address.rec !== null;
  const [frame, setFrame] = useOwnParams('frame');
  const services = frame.main === 'services';
  const listView = frame.lv === null || probe ? null : (FILLED.listview.find((c) => c.view === frame.lv) ?? null);

  return (
    <div className="flex h-full flex-col text-sm" data-testid="frame" data-narrow={narrow}>
      <header className="flex flex-wrap items-center gap-2 border-b border-line bg-panel px-3 py-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2 outline-none" data-slot="bar" {...region('bar', 'Time and actions')}>
          <Slot name="bar" probe={probe} />
          <div className="ml-auto flex items-center gap-2" data-slot="tools">
            <Slot name="tools" probe={probe} />
          </div>
        </div>
        <div className="flex overflow-hidden rounded border border-line" role="group" aria-label="View">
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
            <DialogTrigger className="rounded border border-line px-2 py-0.5">Fields</DialogTrigger>
            <DialogContent title="Fields" side="left">
              <div data-slot="fields" className="outline-none" {...region('fields', 'Fields')}>
                <Slot name="fields" probe={probe} />
              </div>
            </DialogContent>
          </Dialog>
        ) : null}
        <button
          type="button"
          className="rounded border border-line px-2 py-0.5"
          aria-label={`Colours: ${THEME_WORD[choice].toLowerCase()}; switch to ${THEME_WORD[THEME_NEXT[choice]].toLowerCase()}`}
          onClick={() => setChoice(THEME_NEXT[choice])}
        >
          {THEME_WORD[choice]}
        </button>
      </header>

      {problems.length > 0 ? (
        <div role="status" className="flex items-start gap-2 border-b border-amber-400 bg-amber-50 px-3 py-1 text-amber-900 dark:bg-amber-950 dark:text-amber-100" data-testid="address-problems">
          <span className="flex-1">Parts of the address could not be read and were left at their defaults: {problems.join('; ')}</span>
          <button type="button" className="rounded border border-amber-400 px-1.5" onClick={() => addressStore().dismissProblems()}>
            Dismiss
          </button>
        </div>
      ) : null}

      <div className="border-b border-line px-3 py-2 outline-none" data-slot="query" {...region('query', 'Query')}>
        <Slot name="query" probe={probe} />
      </div>
      <div className="outline-none empty:hidden" data-slot="notice" {...region('notice', 'Notices')}>
        <Slot name="notice" probe={probe} />
      </div>
      {services ? (
        <main className="min-h-0 flex-1 overflow-auto outline-none" data-slot="services" {...region('services', 'Services')}>
          <Slot name="services" probe={probe} />
        </main>
      ) : (
        <>
          <div className="border-b border-line px-3 py-2 outline-none" data-slot="chart" {...region('chart', 'Chart')}>
            <Slot name="chart" probe={probe} />
          </div>

          <main className="flex min-h-0 flex-1">
            {!narrow ? (
              <aside className="w-72 shrink-0 overflow-auto border-r border-line p-2 outline-none" data-slot="fields" {...region('fields', 'Fields')}>
                <Slot name="fields" probe={probe} />
              </aside>
            ) : null}
            <section className="relative min-w-0 flex-1 overflow-auto outline-none" data-slot="list" {...region('list', 'List')}>
              {listView ? (
                <div className="h-full" data-slot="listview" data-view={listView.view}>
                  <listView.Component />
                </div>
              ) : (
                <Slot name="list" probe={probe} />
              )}
              {narrow && recordOpen ? (
                <div className="absolute inset-0 z-10 overflow-auto bg-panel p-2 outline-none" data-slot="record" {...region('record', 'Record')}>
                  <Slot name="record" probe={probe} />
                </div>
              ) : null}
            </section>
            {!narrow && recordOpen ? (
              <aside className="w-[28rem] shrink-0 overflow-auto border-l border-line bg-panel p-2 outline-none" data-slot="record" {...region('record', 'Record')}>
                <Slot name="record" probe={probe} />
              </aside>
            ) : null}
          </main>
        </>
      )}

      {import.meta.env.DEV ? <DevPanel /> : null}
    </div>
  );
}
