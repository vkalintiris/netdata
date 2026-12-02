// The chart of matches over time (design 3.3): the total, the field it is broken down by, the legend, the
// plot, the line of what is counted with stop and continue, and the issues. Its timeline travels in the
// question's one `stats` request (`state/stats.ts`); while live, it draws the window the view slides to.

import { useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { num, progressWords, totalWords } from '../../lib/coverage';
import { shortName } from '../../lib/fieldpath';
import { openListAt, zoomAsHistoryStep } from '../../state/actions';
import { useQuery } from '../../state/query';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { useStatsTimeline } from '../../state/stats';
import { addressStore, useAddress, useOwnParams } from '../../state/store';
import { anchorFor, zoomRange } from './actions';
import { ByPicker } from './ByPicker';
import { edgesOf, timelineStep, type Edge } from './grid';
import { useGrid, useWidth } from './hooks';
import { Legend, Swatch } from './Legend';
import { buildModel, shown, TOP_CHOICES } from './model';
import { Plot } from './Plot';
import { TableView } from './TableView';
import { barNotes, issueLines, liveWords, sharedWords, spanText, stepRefusalWords } from './words';

const HEIGHT = 140;

const CHART_KEYS: readonly Shortcut[] = [{ keys: ['Enter'], label: 'Take the first field found', scope: 'chart' }];

export function Chart() {
  useShortcuts(CHART_KEYS);
  const query = useQuery();
  const { zone, order, paused, range } = useAddress();
  const [own, setOwn] = useOwnParams('chart');
  const by = own.by === '' ? undefined : own.by;
  // Not in the address yet (no parameter for it): kept while the page is open.
  const top = Number(own.byn);
  const [ref, rawWidth, width] = useWidth();
  const grid = useGrid(query, zone, width);
  const asked = grid ? timelineStep(grid, grid, by !== undefined) : null;
  const v = useStatsTimeline(asked ? { step: asked.step, origin: asked.origin, ...(by !== undefined ? { by } : {}) } : null);
  const [hover, setHover] = useState<{ index: number; left: number } | null>(null);
  // Memoized: a new `covered` on every render would redraw the plot on every hover.
  const { window: win, covered } = useMemo(() => shown(query, { window: v.window, covered: v.covered, head: v.head }), [query, v.window, v.covered, v.head]);

  const edges = useMemo(() => (grid ? (win.after === grid.after && win.before === grid.before ? grid.edges : edgesOf(grid, win)) : null), [grid, win]);
  const model = useMemo(
    () =>
      edges
        ? buildModel({
            edges,
            timeline: v.data,
            by,
            covered: v.data ? covered : null,
            settledBefore: v.settledBefore,
            top,
          })
        : null,
    [edges, v.data, covered, v.settledBefore, by, top],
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
  const onRow = useCallback((span: Edge) => openListAt(anchorFor(span, order)), [order]);
  const onZoom = useCallback(
    (a: number, b: number) => {
      const r = zoomRange(a, b, win);
      if (r) zoomAsHistoryStep(r.after, r.before);
    },
    [win],
  );

  // A refusal of the step (more buckets than the plugin counts by a field) says so in words, without Retry.
  const refusedStep = v.state.kind === 'failed' && v.state.failure.kind === 'rejected' && v.state.failure.error.at === '/timeline/step';
  const s = refusedStep && v.state.kind === 'failed' ? { ...v.state, message: stepRefusalWords(by) } : v.state;
  const hasData = v.data !== null;
  const total = hasData && model ? model.total : null;
  const running = (s.kind === 'loading' && !v.afterList) || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null);
  const waiting = s.kind === 'counting' && s.waiting !== null;
  const done = s.kind === 'complete' || s.kind === 'incomplete';
  const issues = issueLines(v.issues, by);
  const shared = sharedWords(v.sharedWith);
  const countedAfter = done ? win.after : (covered?.after ?? null);
  const hovered = hover && model ? model.bars[hover.index] : undefined;
  // While live the slid window's length drifts by seconds ("15.1 minutes"); the line names the range asked.
  const lineWindow = v.head ? query : win;

  // After Include, Exclude or "Only this" from the legend, the legend is drawn again for the new question and
  // the focused series may go: the focus then returns to the legend, or to the chart's field picker, never
  // to the page's body. It stops once the focus is moved out of the chart.
  const root = useRef<HTMLDivElement>(null);
  const keepFocus = useRef(false);
  useLayoutEffect(() => {
    const el = root.current;
    if (!keepFocus.current || !el) return;
    const a = document.activeElement;
    if (a && a !== document.body) {
      if (!el.contains(a)) keepFocus.current = false;
      return;
    }
    (el.querySelector<HTMLElement>('[data-testid=chart-legend] button') ?? el.querySelector<HTMLElement>('[data-testid=chart-by]'))?.focus({ preventScroll: true });
  });

  const showTop = by !== undefined && by !== 'level' && model?.series.some((sr) => sr.kind === 'value') === true;
  return (
    <div
      ref={root}
      className="flex flex-col gap-1"
      data-testid="chart"
      data-state={s.kind}
      data-total={total ?? ''}
      onBlur={(e) => {
        if (e.relatedTarget instanceof Node && !e.currentTarget.contains(e.relatedTarget)) keepFocus.current = false;
      }}
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <ByPicker by={own.by === '' ? 'level' : own.by} onPick={(key) => setOwn({ by: key })} />
        {model ? <TableView model={model} zone={zone} window={win} by={by} onRow={onRow} /> : null}
        {/* Its place is held, out of sight, after the controls that are always there: appearing, it moves none of
            them (a click aimed at "Table" would land on it). */}
        <div
          className={`flex overflow-hidden rounded border border-line text-xs ${showTop ? '' : 'invisible'}`}
          role="group"
          aria-label="Values shown"
          aria-hidden={showTop ? undefined : true}
          inert={showTop ? undefined : true}
          data-testid="chart-top"
        >
          {TOP_CHOICES.map((n) => (
            <button key={n} type="button" aria-pressed={top === n} className={`px-1.5 ${top === n ? 'bg-accent text-accent-fg' : ''}`} onClick={() => setOwn({ byn: String(n) as typeof own.byn })}>
              {n}
            </button>
          ))}
        </div>
        {/* After the controls: a count that grows ("… in the newest 2 of 6 hours") moves none of them. */}
        <span className="text-xs text-muted">Matches</span>
        <span className="text-lg font-semibold tabular-nums" data-testid="chart-total">
          {totalWords(total, s, win, covered)}
        </span>
        {model ? <Legend model={model} by={by} top={top} onMenuClosed={() => (keepFocus.current = true)} /> : null}
      </div>
      {model?.overlap && by !== undefined ? (
        <p className="text-xs text-muted" data-testid="chart-overlap">
          A record can have several values of {shortName(by)} and is counted under each: the series overlap, so they are
          drawn as lines over the total, not stacked.
        </p>
      ) : null}
      {model?.short && by !== undefined ? (
        <p className="text-xs text-muted" data-testid="chart-short">
          The series of {shortName(by)} add up to less than the count in some bars, so they are drawn as lines over
          the total, not stacked.
        </p>
      ) : null}

      <div ref={ref} className="relative" style={{ height: HEIGHT }} onMouseLeave={() => setHover(null)}>
        {model && rawWidth > 0 ? (
          <Plot
            model={model}
            window={win}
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
              {hovered.coverage === 'none' ? 'not counted yet' : `${num(hovered.count)} ${hovered.count === 1 ? 'match' : 'matches'}`}
            </div>
            {hovered.coverage !== 'none' && by !== undefined
              ? model.series.map((sr, i) =>
                  hovered.values[i] ? (
                    <div key={sr.id} className="flex items-center gap-1 tabular-nums">
                      <Swatch series={sr} /> <span className="truncate">{sr.name}</span> <span className="ml-auto pl-2">{num(hovered.values[i]!)}</span>
                    </div>
                  ) : null,
                )
              : null}
            {barNotes(hovered, hover.index, model.bars.length, v.settledBefore === null ? null : addressStore().now() / 1000 - v.settledBefore).map((n) => (
              <div key={n} className="text-muted">
                {n}
              </div>
            ))}
          </div>
        ) : null}
      </div>

      {/* As tall without its buttons as with them: a Stop that comes and goes moves nothing below. */}
      <div className="flex min-h-[1.125rem] flex-wrap items-center gap-2 text-xs text-muted" data-testid="chart-line" data-waiting={s.kind === 'counting' ? (s.waiting ?? '') : ''}>
        <span>{progressWords({ state: s, window: lineWindow, covered, estimateMs: v.estimateMs, hasData, afterList: v.afterList })}</span>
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
        {s.kind === 'failed' && !refusedStep ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={v.retry}>
            Retry
          </button>
        ) : null}
        {shared !== null && (running || waiting) ? <span>{shared}</span> : null}
      </div>
      {/* Until the whole range is counted, the line above says what the chart covers. */}
      {v.head && done ? (
        <p className="text-xs text-muted" data-testid="chart-live">
          {liveWords(v.head, win, zone, paused)}
        </p>
      ) : range.kind === 'relative' ? (
        // A range that follows the present shows the live line once counted: its place is held while counting,
        // so that a new search does not move the list and the record below.
        <p className="text-xs" aria-hidden="true" data-testid="chart-live-place">
          {'\u00a0'}
        </p>
      ) : null}
      {issues.length > 0 ? (
        <ul className="text-xs text-amber-800 dark:text-amber-300" data-testid="chart-issues" aria-label="Incomplete">
          {issues.map((i) => (
            <li key={i}>{i}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
