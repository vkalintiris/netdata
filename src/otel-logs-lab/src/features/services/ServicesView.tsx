// Services at a glance (design 3.11, inventory U43): the services of the range with their volume over time
// and their errors, from two timelines broken down by the service name, asked through the stats coordinator:
// one under the page's conditions, one under those and "level is at least error" (one request for every
// service, not one per service). A table that sorts by name, records, errors or error share, searches, and is
// drawn virtually; a row leads into the logs with that service filtered, and can be expanded to its own
// chart by level. Sort, direction, search and expanded rows live in the address (`ss`, `sd`, `sq`, `sx`).

import { useVirtualizer } from '@tanstack/react-virtual';
import { useEffect, useMemo, useRef } from 'react';
import { ValueMenu } from '../../components/ValueMenu';
import { num, totalWords } from '../../lib/coverage';
import { offsetSeconds } from '../../lib/time';
import { showServiceLogs } from '../../state/actions';
import { announce } from '../../state/announce';
import { useNarrow } from '../../state/frame';
import { useQuery } from '../../state/query';
import { useStatsTimeline } from '../../state/stats';
import { addressStore, useAddress, useOwnParams } from '../../state/store';
import { Expanded, EXPANDED_PX } from './Expanded';
import {
  buildServices,
  ERRORS,
  filterServices,
  labelOf,
  SERVICE_KEY,
  servicesGrid,
  sortServices,
  uncountedColumns,
  axisEnds,
  type ServiceRow,
  type SortDir,
  type SortKey,
} from './model';
import { Progress, type ProgressView } from './Progress';
import { Spark } from './Spark';

const ROW_PX = 32;
const LIST_PX = 560;

const keyOf = (name: string | null) => (name === null ? '\u0000' : `=${name}`);

export function percent(share: number): string {
  if (share > 0 && share < 0.001) return '<0.1%';
  return `${(share * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
}

/** A count that may still grow: grey, with "+", so that it never reads as final. */
function Count({ n, final, what }: { n: number | null; final: boolean; what: string }) {
  if (n === null) return <span className="text-muted" title={`${what}: not counted yet`}>…</span>;
  if (final) return <>{num(n)}</>;
  return (
    <span className="italic text-muted" title={`${what}: at least ${num(n)}, the count is not finished`}>
      {num(n)}+
    </span>
  );
}

/** A share of two counts that may still move: grey, with "≈". */
function Share({ share, final, what }: { share: number | null; final: boolean; what: string }) {
  if (share === null) return <span className="text-muted" title={`${what}: not counted yet`}>…</span>;
  if (final) return <>{percent(share)}</>;
  return (
    <span className="italic text-muted" title={`${what}: from the part counted so far, not final`}>
      ≈{percent(share)}
    </span>
  );
}

const DEFAULT_DIR: Record<SortKey, SortDir> = { volume: 'desc', name: 'asc', errors: 'desc', errorShare: 'desc' };

export function ServicesView() {
  const query = useQuery();
  const { zone } = useAddress();
  const axis = useMemo(() => axisEnds(query, zone, true), [query, zone]);
  const narrow = useNarrow();
  const timeline = useMemo(() => ({ ...servicesGrid(query, offsetSeconds(zone, query.before * 1000)), by: SERVICE_KEY }), [query, zone]);
  const v = useStatsTimeline(timeline);
  const e = useStatsTimeline(timeline, ERRORS);
  const model = useMemo(() => buildServices(v.data, query, e.data), [v.data, e.data, query]);
  const done = v.state.kind === 'complete' || v.state.kind === 'incomplete';
  const errorsDone = e.state.kind === 'complete' || e.state.kind === 'incomplete';
  const notCounted = uncountedColumns(query, v.covered, done, model.columns);

  const [own, setOwn] = useOwnParams('services');
  const sort: { key: SortKey; dir: SortDir } = { key: own.ss, dir: own.sd };
  const expanded = useMemo(() => new Set(own.sx.map(keyOf)), [own.sx]);
  const rows = useMemo(() => sortServices(filterServices(model.rows, own.sq), sort.key, sort.dir), [model.rows, own.sq, sort.key, sort.dir]);

  const toggleSort = (key: SortKey) => {
    const dir = sort.key === key ? (sort.dir === 'asc' ? 'desc' : 'asc') : DEFAULT_DIR[key];
    setOwn({ ss: key, sd: dir });
  };
  // Read at the click, so that two quick toggles do not overwrite each other.
  const toggle = (name: string | null) => {
    const sx = addressStore().get().address.sx;
    setOwn({ sx: sx.includes(name) ? sx.filter((n) => n !== name) : [...sx, name] });
  };

  // Said once when the count of a question ends; the numbers themselves are not a live region.
  const said = useRef<string | null>(null);
  const questionKey = `${query.after}-${query.before}-${JSON.stringify(query.where)}-${query.text?.value ?? ''}`;
  useEffect(() => {
    if (!done || !errorsDone || said.current === questionKey) return;
    said.current = questionKey;
    announce(`Services counted: ${num(model.rows.length)} ${model.rows.length === 1 ? 'service' : 'services'}, ${num(model.total)} records, ${num(model.errors ?? 0)} errors.`);
  }, [done, errorsDone, questionKey, model.rows.length, model.total, model.errors]);

  const total = v.data ? model.total : null;
  const ariaSort = (key: SortKey) => (sort.key === key ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none');
  const arrow = (key: SortKey) => (sort.key === key ? (sort.dir === 'asc' ? ' ▲' : ' ▼') : '');
  const errorsOfMatches = model.errors !== null && model.total > 0 ? model.errors / model.total : null;
  const cols = { narrow };
  // While both counts are in the same state, the records line's buttons act on both, so one click does.
  const together = v.state.kind === e.state.kind && (v.state.kind !== 'counting' || e.state.kind !== 'counting' || v.state.waiting === e.state.waiting);
  const both = useMemo(
    () => ({
      ...v,
      stop: () => {
        v.stop();
        e.stop();
      },
      continue: () => {
        v.continue();
        e.continue();
      },
      retry: () => {
        v.retry();
        e.retry();
      },
    }),
    [v, e],
  );

  return (
    <div className="flex flex-col gap-2 p-3" data-testid="services" data-state={v.state.kind} data-errors-state={e.state.kind}>
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 className="font-semibold">Services</h2>
        <span className="text-xs text-muted">Matches</span>
        <span className="text-lg font-semibold tabular-nums" data-testid="services-total">
          {totalWords(total, v.state, query, v.covered)}
        </span>
        <span className="text-xs text-muted">Errors</span>
        <span className="tabular-nums" data-testid="services-errors" title="Records at level error or above, under the page's conditions">
          <Count n={model.errors} final={errorsDone} what="Errors" />
          {errorsOfMatches !== null ? (
            <span className="text-xs text-muted">
              {' '}
              (<Share share={errorsOfMatches} final={errorsDone && done} what="Errors of the matches" /> of the matches)
            </span>
          ) : null}
        </span>
        {v.data ? (
          <span className="text-xs text-muted" data-testid="services-count">
            {num(model.rows.length)} {model.rows.length === 1 ? 'service' : 'services'}
            {model.rows.some((r) => r.name === null) ? ' (one of them: records without a service name)' : ''}
          </span>
        ) : null}
      </div>
      <Progress view={together ? both : v} window={query} hasData={v.data !== null} issueKey={SERVICE_KEY} testid="services-line" label="Records:" />
      <Progress view={e} window={query} hasData={e.data !== null} issueKey={SERVICE_KEY} testid="services-errors-line" label="Errors:" except={[v]} controls={!together} />
      {model.unlisted > 0 ? (
        <p className="text-xs text-amber-800 dark:text-amber-300" data-testid="services-unlisted">
          More services exist than are listed: in each part of the count, the services not among the 200 with the most records are counted
          together. {num(model.unlisted)} {model.unlisted === 1 ? 'record belongs' : 'records belong'} to them: they are in the total but in no
          row.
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
          value={own.sq}
          onChange={(ev) => setOwn({ sq: ev.target.value })}
          placeholder="Search services"
          aria-label="Search services by name"
          className="w-64 rounded border border-line bg-panel px-1.5 py-0.5"
          data-testid="services-search"
        />
        {own.sq.trim() !== '' && v.data ? (
          <span className="text-xs text-muted" data-testid="services-found">
            {num(rows.length)} of {num(model.rows.length)}
          </span>
        ) : null}
        <span className="text-xs text-muted">
          Errors: records at level error or above. Each small chart is scaled to its own peak, errors in red at the foot;{' '}
          {done && errorsDone ? 'shaded: not counted.' : 'grey numbers are not final; shaded: not counted yet.'}
        </span>
      </div>

      <div role="table" aria-label="Services of the range" aria-rowcount={rows.length + 1} className="flex min-w-0 flex-col text-sm">
        <div role="row" className="flex items-center gap-2 border-b border-line px-1 py-1 text-xs text-muted">
          <span role="columnheader" className="w-5" aria-label="Expand" />
          <span role="columnheader" aria-sort={ariaSort('name')} className="min-w-0 flex-1">
            <button type="button" onClick={() => toggleSort('name')} data-testid="sort-name">
              Service{arrow('name')}
            </button>
          </span>
          <span role="columnheader" aria-sort={ariaSort('volume')} className="w-24 text-right">
            <button type="button" onClick={() => toggleSort('volume')} data-testid="sort-volume">
              Records{arrow('volume')}
            </button>
          </span>
          {!cols.narrow ? (
            <span role="columnheader" className="w-16 text-right">
              Share
            </span>
          ) : null}
          <span role="columnheader" aria-sort={ariaSort('errors')} className="w-20 text-right">
            <button type="button" onClick={() => toggleSort('errors')} data-testid="sort-errors">
              Errors{arrow('errors')}
            </button>
          </span>
          <span role="columnheader" aria-sort={ariaSort('errorShare')} className="w-24 text-right">
            <button type="button" onClick={() => toggleSort('errorShare')} data-testid="sort-error-share" title="Errors over the service's records">
              Error share{arrow('errorShare')}
            </button>
          </span>
          {!cols.narrow ? (
            <span role="columnheader" className="ml-2 flex w-36 justify-between tabular-nums" title={`Over time: ${axis.start} to ${axis.end}`} data-testid="services-axis">
              <span className="sr-only">Over time: </span>
              <span>{axis.start}</span>
              <span className="sr-only"> to </span>
              <span>{axis.end}</span>
            </span>
          ) : null}
          <span role="columnheader" className="w-24" aria-label="Logs" />
        </div>
        {v.data && rows.length === 0 ? (
          <div className="px-1 py-2 text-xs text-muted">{own.sq.trim() !== '' ? `No service name contains “${own.sq.trim()}”.` : 'No records match in the range.'}</div>
        ) : null}
        <VirtualRows rows={rows} expanded={expanded} onToggle={toggle} page={v} notCounted={notCounted} final={done} errorsFinal={errorsDone} narrow={cols.narrow} cut={v.data?.cut} />
      </div>
    </div>
  );
}

interface LineProps {
  /** The records count, whose issue lines an expanded chart does not repeat. */
  page: ProgressView;
  notCounted: number;
  final: boolean;
  errorsFinal: boolean;
  narrow: boolean;
  /** Service names cut at 256 bytes (R10): no exact condition, so no "Show logs". */
  cut: readonly string[] | undefined;
}

function VirtualRows({ rows, expanded, onToggle, ...line }: { rows: ServiceRow[]; expanded: ReadonlySet<string>; onToggle: (name: string | null) => void } & LineProps) {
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
              <ServiceLine row={r} open={open} onToggle={() => onToggle(r.name)} {...line} />
              {open ? <Expanded service={r.name} page={line.page} /> : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

function ServiceLine({ row: r, open, onToggle, page: _page, notCounted, final, errorsFinal, narrow, cut }: { row: ServiceRow; open: boolean; onToggle: () => void } & LineProps) {
  const isCut = r.name !== null && (cut?.includes(r.name) ?? false);
  const label = isCut ? `${labelOf(r.name)}…` : labelOf(r.name);
  const errorsWords = r.errors === null ? '' : `, ${num(r.errors)} errors${errorsFinal ? '' : ' so far'}`;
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
        <ValueMenu fieldKey={SERVICE_KEY} value={r.name} cut={isCut} fieldActions={false}>
          <button type="button" className={`max-w-full truncate text-left hover:underline ${r.name === null ? 'italic text-muted' : ''}`} title={label}>
            {label}
          </button>
        </ValueMenu>
      </span>
      <span role="cell" className="w-24 text-right tabular-nums" data-testid="service-records">
        <Count n={r.count} final={final} what="Records" />
      </span>
      {!narrow ? (
        <span role="cell" className="w-16 text-right tabular-nums text-muted">
          <Share share={r.share} final={final} what="Share of the matches" />
        </span>
      ) : null}
      <span role="cell" className="w-20 text-right tabular-nums" data-testid="service-errors">
        <Count n={r.errors} final={errorsFinal} what="Errors" />
      </span>
      <span role="cell" className="w-24 text-right tabular-nums" data-testid="service-error-share">
        <Share share={r.errorShare} final={final && errorsFinal} what="Error share" />
      </span>
      {!narrow ? (
        <span role="cell" className="ml-2 w-36">
          <Spark values={r.columns} errors={r.errorColumns} notCounted={notCounted} label={`${label}: ${num(r.count)} records${errorsWords} over the range`} />
        </span>
      ) : null}
      <span role="cell" className="w-24 text-right">
        <button
          type="button"
          className="rounded border border-line px-1.5 text-xs disabled:opacity-40"
          disabled={isCut}
          title={isCut ? 'This name is cut at 256 bytes: its logs cannot be chosen by name' : undefined}
          onClick={() => showServiceLogs(r.name)}
          aria-label={`Show the logs of ${label}`}
          data-testid="service-logs"
        >
          Show logs
        </button>
      </span>
    </div>
  );
}
