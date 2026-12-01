// Services at a glance (design 3.11, inventory U43): the services of the range with their volume over time,
// from one timeline broken down by the service name, asked through the stats coordinator. A table that
// sorts by name or volume, searches, and is drawn virtually; a row leads into the logs with that service
// filtered, and can be expanded to its own chart by level.

import { useVirtualizer } from '@tanstack/react-virtual';
import { useEffect, useMemo, useRef, useState } from 'react';
import { ValueMenu } from '../../components/ValueMenu';
import { num, totalWords } from '../../lib/coverage';
import { offsetSeconds } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useStatsTimeline } from '../../state/stats';
import { useAddress } from '../../state/store';
import { showServiceLogs } from './actions';
import { Expanded, EXPANDED_PX } from './Expanded';
import {
  buildServices,
  filterServices,
  labelOf,
  SERVICE_KEY,
  servicesGrid,
  sortServices,
  uncountedColumns,
  type ServiceRow,
  type SortDir,
  type SortKey,
} from './model';
import { Progress } from './Progress';
import { Spark } from './Spark';

const ROW_PX = 32;
const LIST_PX = 560;

const keyOf = (name: string | null) => (name === null ? '\u0000' : `=${name}`);

function percent(share: number): string {
  if (share > 0 && share < 0.001) return '<0.1%';
  return `${(share * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
}

export function ServicesView() {
  const query = useQuery();
  const { zone } = useAddress();
  const grid = useMemo(() => servicesGrid(query, offsetSeconds(zone, query.before * 1000)), [query, zone]);
  const v = useStatsTimeline({ ...grid, by: SERVICE_KEY });
  const model = useMemo(() => buildServices(v.data, query), [v.data, query]);
  const done = v.state.kind === 'complete' || v.state.kind === 'incomplete';
  const notCounted = uncountedColumns(query, v.covered, done, model.columns);

  const [term, setTerm] = useState('');
  const [sort, setSort] = useState<{ key: SortKey; dir: SortDir }>({ key: 'volume', dir: 'desc' });
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const rows = useMemo(() => sortServices(filterServices(model.rows, term), sort.key, sort.dir), [model.rows, term, sort]);

  const toggleSort = (key: SortKey) =>
    setSort((s) => (s.key === key ? { key, dir: s.dir === 'asc' ? 'desc' : 'asc' } : { key, dir: key === 'name' ? 'asc' : 'desc' }));
  const toggle = (name: string | null) =>
    setExpanded((e) => {
      const n = new Set(e);
      const k = keyOf(name);
      if (n.has(k)) n.delete(k);
      else n.add(k);
      return n;
    });

  const total = v.data ? model.total : null;
  const ariaSort = (key: SortKey) => (sort.key === key ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none');

  return (
    <div className="flex flex-col gap-2 p-3" data-testid="services" data-state={v.state.kind}>
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 className="font-semibold">Services</h2>
        <span className="text-xs text-muted">Matches</span>
        <span className="text-lg font-semibold tabular-nums" data-testid="services-total" aria-live="polite">
          {totalWords(total, v.state, query, v.covered)}
        </span>
        {v.data ? (
          <span className="text-xs text-muted" data-testid="services-count">
            {num(model.rows.length)} {model.rows.length === 1 ? 'service' : 'services'}
            {model.rows.some((r) => r.name === null) ? ' (one of them: records without a service name)' : ''}
          </span>
        ) : null}
      </div>
      <Progress view={v} window={query} hasData={v.data !== null} issueKey={SERVICE_KEY} testid="services-line" />
      {model.unlisted > 0 ? (
        <p className="text-xs text-amber-800 dark:text-amber-300" data-testid="services-unlisted">
          More services exist than are listed: the plugin names at most 200 services per bar, and{' '}
          {num(model.unlisted)} {model.unlisted === 1 ? 'record belongs' : 'records belong'} to services beyond them. They
          are in the total but in no row.
        </p>
      ) : null}
      {model.uncounted > 0 ? (
        <p className="text-xs text-amber-800 dark:text-amber-300" data-testid="services-uncounted">
          {num(model.uncounted)} records could not be attributed to a service: they are in the total but in no row.
        </p>
      ) : null}
      {model.overlap ? (
        <p className="text-xs text-muted" data-testid="services-overlap">
          Some records carry several service names and are counted under each: the shares add up to more than 100%.
        </p>
      ) : null}

      <div className="flex flex-wrap items-center gap-2">
        <input
          type="search"
          value={term}
          onChange={(e) => setTerm(e.target.value)}
          placeholder="Search services"
          aria-label="Search services"
          className="w-64 rounded border border-line bg-panel px-1.5 py-0.5"
          data-testid="services-search"
        />
        {term.trim() !== '' && v.data ? (
          <span className="text-xs text-muted">
            {num(rows.length)} of {num(model.rows.length)}
          </span>
        ) : null}
        <span className="text-xs text-muted">Each small chart is scaled to its own peak; shaded: not counted yet.</span>
      </div>

      <div role="table" aria-label="Services of the range" aria-rowcount={rows.length + 1} className="flex min-w-0 flex-col text-sm">
        <div role="row" className="flex items-center gap-2 border-b border-line px-1 py-1 text-xs text-muted">
          <span role="columnheader" className="w-5" aria-label="Expand" />
          <span role="columnheader" aria-sort={ariaSort('name')} className="min-w-0 flex-1">
            <button type="button" onClick={() => toggleSort('name')} data-testid="sort-name">
              Service {sort.key === 'name' ? (sort.dir === 'asc' ? '▲' : '▼') : ''}
            </button>
          </span>
          <span role="columnheader" aria-sort={ariaSort('volume')} className="w-24 text-right">
            <button type="button" onClick={() => toggleSort('volume')} data-testid="sort-volume">
              Records {sort.key === 'volume' ? (sort.dir === 'asc' ? '▲' : '▼') : ''}
            </button>
          </span>
          <span role="columnheader" className="w-16 text-right">
            Share
          </span>
          <span role="columnheader" className="w-36">
            Over time
          </span>
          <span role="columnheader" className="w-24" aria-label="Logs" />
        </div>
        {v.data && rows.length === 0 ? (
          <div className="px-1 py-2 text-xs text-muted">{term.trim() !== '' ? `No service name contains “${term.trim()}”.` : 'No records match in the range.'}</div>
        ) : null}
        <VirtualRows rows={rows} expanded={expanded} onToggle={toggle} notCounted={notCounted} />
      </div>
    </div>
  );
}

function VirtualRows({
  rows,
  expanded,
  onToggle,
  notCounted,
}: {
  rows: ServiceRow[];
  expanded: ReadonlySet<string>;
  onToggle: (name: string | null) => void;
  notCounted: number;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // The lab does not run the React Compiler, so its warning about memoizing this hook does not apply.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: (i) => ROW_PX + (expanded.has(keyOf(rows[i]?.name ?? null)) ? EXPANDED_PX : 0),
    overscan: 8,
    initialRect: { width: 900, height: LIST_PX },
  });
  // Sizes are estimates that change with the expanded set and the order: measured again on each change.
  useEffect(() => virtualizer.measure(), [virtualizer, expanded, rows]);
  let height = 0;
  for (const r of rows) height += ROW_PX + (expanded.has(keyOf(r.name)) ? EXPANDED_PX : 0);

  return (
    <div ref={parentRef} className="overflow-auto" style={{ height: Math.min(LIST_PX, height), maxHeight: '70vh' }} data-testid="services-rows">
      <div role="rowgroup" className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((vi) => {
          const r = rows[vi.index]!;
          const open = expanded.has(keyOf(r.name));
          return (
            <div
              key={keyOf(r.name)}
              role="row"
              aria-rowindex={vi.index + 2}
              className="absolute left-0 top-0 w-full border-b border-line"
              style={{ height: vi.size, transform: `translateY(${vi.start}px)` }}
              data-testid="service-row"
              data-name={r.name ?? ''}
            >
              <ServiceLine row={r} open={open} onToggle={() => onToggle(r.name)} notCounted={notCounted} />
              {open ? <Expanded service={r.name} /> : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

function ServiceLine({ row: r, open, onToggle, notCounted }: { row: ServiceRow; open: boolean; onToggle: () => void; notCounted: number }) {
  const label = labelOf(r.name);
  return (
    <div className="flex items-center gap-2 px-1" style={{ height: ROW_PX }}>
      <span role="cell" className="w-5">
        <button
          type="button"
          aria-expanded={open}
          aria-label={`${open ? 'Hide' : 'Show'} the chart by level of ${label}`}
          className="w-5 text-muted"
          onClick={onToggle}
          data-testid="service-expand"
        >
          {open ? '▾' : '▸'}
        </button>
      </span>
      <span role="cell" className="min-w-0 flex-1 truncate">
        <ValueMenu fieldKey={SERVICE_KEY} value={r.name} fieldActions={false}>
          <button type="button" className={`max-w-full truncate text-left hover:underline ${r.name === null ? 'italic text-muted' : ''}`} title={label}>
            {label}
          </button>
        </ValueMenu>
      </span>
      <span role="cell" className="w-24 text-right tabular-nums">
        {num(r.count)}
      </span>
      <span role="cell" className="w-16 text-right tabular-nums text-muted">
        {percent(r.share)}
      </span>
      <span role="cell" className="w-36">
        <Spark values={r.columns} notCounted={notCounted} label={`${label}: ${num(r.count)} records over the range`} />
      </span>
      <span role="cell" className="w-24 text-right">
        <button type="button" className="rounded border border-line px-1.5 text-xs" onClick={() => showServiceLogs(r.name)} data-testid="service-logs">
          Show logs
        </button>
      </span>
    </div>
  );
}
