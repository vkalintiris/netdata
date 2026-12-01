// The chart of matches over time (design 3.3): the total, the field it is broken down by, the legend, the
// plot, the line of what is counted with stop and continue, and the issues. Its timeline travels in the
// question's one `stats` request (`state/stats.ts`).

import { useCallback, useMemo, useState } from 'react';
import { shortName } from '../../lib/fieldpath';
import { useQuery } from '../../state/query';
import { useStatsTimeline } from '../../state/stats';
import { useAddress, useOwnParams } from '../../state/store';
import { anchorFor, openListAt, setRange, zoomRange } from './actions';
import { ByPicker } from './ByPicker';
import { useGrid, useWidth } from './hooks';
import { Legend, Swatch } from './Legend';
import { buildModel } from './model';
import { Plot } from './Plot';
import { TableView } from './TableView';
import { barNotes, coverageWords, issueWords, number, spanText, totalWords } from './words';

const HEIGHT = 140;

export function Chart() {
  const query = useQuery();
  const { zone, order } = useAddress();
  const [own, setOwn] = useOwnParams('chart');
  const by = own.by === '' ? undefined : own.by;
  const [ref, rawWidth, width] = useWidth();
  const grid = useGrid(query, zone, width);
  const v = useStatsTimeline(grid ? { step: grid.step, origin: grid.origin, ...(by !== undefined ? { by } : {}) } : null);
  const [hover, setHover] = useState<{ index: number; left: number } | null>(null);

  const model = useMemo(
    () =>
      grid
        ? buildModel({
            edges: grid.edges,
            timeline: v.data,
            by,
            covered: v.data ? v.covered : null,
            settledBefore: v.settledBefore,
          })
        : null,
    [grid, v.data, v.covered, v.settledBefore, by],
  );

  const onHover = useCallback((h: { index: number; left: number } | null) => {
    setHover((prev) => (prev?.index === h?.index ? prev : h));
  }, []);
  const onBar = useCallback(
    (i: number) => {
      const bar = model?.bars[i];
      if (bar) openListAt(anchorFor(bar, order));
    },
    [model, order],
  );
  const onZoom = useCallback(
    (a: number, b: number) => {
      const r = zoomRange(a, b, query);
      if (r) setRange(r.after, r.before);
    },
    [query],
  );

  const s = v.state;
  const hasData = v.data !== null;
  const total = hasData && model ? model.total : null;
  const running = s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null);
  const waiting = s.kind === 'counting' && s.waiting !== null;
  const issues = issueWords(v.issues, by);
  const countedAfter = s.kind === 'complete' || s.kind === 'incomplete' ? query.after : (v.covered?.after ?? null);
  const hovered = hover && model ? model.bars[hover.index] : undefined;

  return (
    <div className="flex flex-col gap-1" data-testid="chart" data-state={s.kind} data-total={total ?? ''}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="text-xs text-muted">Matches</span>
        <span className="text-lg font-semibold tabular-nums" data-testid="chart-total" aria-live="polite">
          {totalWords(total, s, v.covered, query)}
        </span>
        <ByPicker by={own.by === '' ? 'level' : own.by} onPick={(key) => setOwn({ by: key })} />
        {model ? <TableView model={model} zone={zone} window={query} by={by} onBar={onBar} /> : null}
        {model ? <Legend model={model} by={by} /> : null}
      </div>
      {model?.overlap && by !== undefined ? (
        <p className="text-xs text-muted" data-testid="chart-overlap">
          A record can have several values of {shortName(by)} and is counted under each: the series overlap, so they are
          drawn as lines over the total, not stacked.
        </p>
      ) : null}
      {model?.unlisted && by !== undefined ? (
        <p className="text-xs text-muted" data-testid="chart-unlisted">
          The answer lists at most 200 values of {shortName(by)} per bar: records of the values beyond them are in the
          total but in no series, so the series are drawn as lines over the total, not stacked.
        </p>
      ) : null}

      <div ref={ref} className="relative" style={{ height: HEIGHT }} onMouseLeave={() => setHover(null)}>
        {model && rawWidth > 0 ? (
          <Plot
            model={model}
            window={query}
            zone={zone}
            width={rawWidth}
            height={HEIGHT}
            countedAfter={countedAfter}
            settledBefore={v.settledBefore}
            onZoom={onZoom}
            onBar={onBar}
            onHover={onHover}
          />
        ) : null}
        {hovered && model && hover ? (
          <div
            role="tooltip"
            className="pointer-events-none absolute top-1 z-10 w-max max-w-xs rounded border border-line bg-panel p-1.5 text-xs shadow"
            style={hover.left > rawWidth / 2 ? { right: rawWidth - hover.left + 12 } : { left: hover.left + 12 }}
            data-testid="chart-hover"
          >
            <div className="font-semibold">{spanText(hovered.start, hovered.end, zone)}</div>
            <div className="tabular-nums">
              {hovered.coverage === 'none' ? 'not counted yet' : `${number(hovered.count)} ${hovered.count === 1 ? 'match' : 'matches'}`}
            </div>
            {hovered.coverage !== 'none' && by !== undefined
              ? model.series.map((sr, i) =>
                  hovered.values[i] ? (
                    <div key={sr.id} className="flex items-center gap-1 tabular-nums">
                      <Swatch series={sr} /> <span className="truncate">{sr.name}</span> <span className="ml-auto pl-2">{number(hovered.values[i]!)}</span>
                    </div>
                  ) : null,
                )
              : null}
            {barNotes(hovered, hover.index, model.bars.length).map((n) => (
              <div key={n} className="text-muted">
                {n}
              </div>
            ))}
          </div>
        ) : null}
      </div>

      <div className="flex flex-wrap items-center gap-2 text-xs text-muted" data-testid="chart-line" data-waiting={s.kind === 'counting' ? (s.waiting ?? '') : ''}>
        <span>{coverageWords({ state: s, covered: v.covered, window: query, estimateMs: v.estimateMs, hasData })}</span>
        {running ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={v.stop}>
            Stop
          </button>
        ) : null}
        {waiting ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={v.continue}>
            Continue
          </button>
        ) : null}
        {s.kind === 'failed' ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={v.retry}>
            Retry
          </button>
        ) : null}
        {v.sharedWith.length > 1 && (running || waiting) ? <span>(also the counts of the open fields)</span> : null}
      </div>
      {issues.length > 0 ? (
        <ul className="text-xs text-amber-800 dark:text-amber-300" data-testid="chart-issues" aria-label="Incomplete">
          {issues.map((i) => (
            <li key={i}>incomplete: {i}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
