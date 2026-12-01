// The layout of design 3: the bar of time and actions, the query bar, the chart, then the fields, the
// list and the record. Each region is a named slot that features fill (see `slots.ts`); an empty slot
// shows the foundation's own placeholder, which proves the plumbing end to end.

import type { ComponentType } from 'react';
import { useAddressState } from '../state/store';
import { Dialog, DialogContent, DialogTrigger } from '../components/ui/Dialog';
import { contributions, type SlotName } from './slots';
import { useNarrow, useTheme } from './theme';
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
};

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
  const [theme, setTheme] = useTheme();
  const recordOpen = address.rec !== null;
  const [frame, setFrame] = useOwnParams('frame');
  const services = frame.main === 'services';

  return (
    <div className="flex h-full flex-col text-sm" data-testid="frame" data-narrow={narrow}>
      <header className="flex flex-wrap items-center gap-2 border-b border-line bg-panel px-3 py-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2" data-slot="bar">
          <Slot name="bar" probe={probe} />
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
          <Dialog>
            <DialogTrigger className="rounded border border-line px-2 py-0.5">Fields</DialogTrigger>
            <DialogContent title="Fields" side="left">
              <div data-slot="fields">
                <Slot name="fields" probe={probe} />
              </div>
            </DialogContent>
          </Dialog>
        ) : null}
        <button
          type="button"
          className="rounded border border-line px-2 py-0.5"
          aria-label={`Switch to ${theme === 'dark' ? 'light' : 'dark'} colours`}
          onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
        >
          {theme === 'dark' ? 'Light' : 'Dark'}
        </button>
      </header>

      {problems.length > 0 ? (
        <div role="status" className="border-b border-amber-400 bg-amber-50 px-3 py-1 text-amber-900 dark:bg-amber-950 dark:text-amber-100" data-testid="address-problems">
          Parts of the address could not be read and were left at their defaults: {problems.join('; ')}
        </div>
      ) : null}

      <div className="border-b border-line px-3 py-2" data-slot="query">
        <Slot name="query" probe={probe} />
      </div>
      {services ? (
        <main className="min-h-0 flex-1 overflow-auto" data-slot="services">
          <Slot name="services" probe={probe} />
        </main>
      ) : (
        <>
          <div className="border-b border-line px-3 py-2" data-slot="chart">
            <Slot name="chart" probe={probe} />
          </div>

          <main className="flex min-h-0 flex-1">
            {!narrow ? (
              <aside className="w-72 shrink-0 overflow-auto border-r border-line p-2" data-slot="fields">
                <Slot name="fields" probe={probe} />
              </aside>
            ) : null}
            <section className="relative min-w-0 flex-1 overflow-auto" data-slot="list">
              <Slot name="list" probe={probe} />
              {narrow && recordOpen ? (
                <div className="absolute inset-0 z-10 overflow-auto bg-panel p-2" data-slot="record">
                  <Slot name="record" probe={probe} />
                </div>
              ) : null}
            </section>
            {!narrow && recordOpen ? (
              <aside className="w-[28rem] shrink-0 overflow-auto border-l border-line bg-panel p-2" data-slot="record">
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
