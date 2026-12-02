// The legend: each series with its colour, its sign and its name, and the count so far. A level or a value
// opens the shared value menu (include, exclude, only this; for a value cut at 256 bytes, only lines
// containing it); "other", "values not listed" and "not counted" are not values: an info mark says what each
// holds, reachable from the keyboard.

import { Info } from '../../components/Info';
import { ValueMenu } from '../../components/ValueMenu';
import { shortName } from '../../lib/fieldpath';
import type { ChartModel, Series } from './model';
import { num } from '../../lib/coverage';
import { unlistedWords } from './words';

export function Swatch({ series }: { series: Series }) {
  return (
    <span
      aria-hidden
      className="inline-flex h-4 min-w-4 items-center justify-center rounded-sm px-0.5 font-mono text-[10px] font-bold leading-none text-white"
      style={{ backgroundColor: series.color }}
    >
      {series.mark}
    </span>
  );
}

function why(s: Series, by: string, top: number): string | undefined {
  if (s.kind === 'other') return `the values of ${shortName(by)} beyond the top ${top}, added together`;
  if (s.kind === 'unlisted') return unlistedWords(by);
  if (s.kind === 'uncounted') return `records in files where ${shortName(by)} has too many values to count; they are in the total`;
  return undefined;
}

export function Legend({ model, by, top, onMenuClosed }: { model: ChartModel; by: string | undefined; top: number; /** A value's menu closed (an action may redraw the legend). */ onMenuClosed?: () => void }) {
  if (by === undefined) return null;
  return (
    <ul className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs" aria-label="Series" data-testid="chart-legend">
      {model.series.map((s) => {
        const body = (
          <>
            <Swatch series={s} />
            <span className="max-w-48 truncate">{s.name}</span>
            <span className="tabular-nums text-muted">{num(s.total)}</span>
          </>
        );
        const filterable = s.kind === 'level' || s.kind === 'value' || s.kind === 'none';
        return (
          <li key={s.id} data-series={s.id}>
            {filterable ? (
              <ValueMenu fieldKey={by} value={s.value ?? null} cut={s.cut === true} onCloseAutoFocus={onMenuClosed}>
                <button
                  type="button"
                  className="inline-flex items-center gap-1 rounded px-0.5 hover:bg-panel"
                  title={s.cut ? `${shortName(by)} starts with ${s.name} (values longer than 256 bytes, cut)` : `${shortName(by)} = ${s.name}`}
                >
                  {body}
                </button>
              </ValueMenu>
            ) : (
              <span className="inline-flex items-center gap-1">
                {body}
                <Info label={`About ${s.name}`}>{why(s, by, top)}</Info>
              </span>
            )}
          </li>
        );
      })}
    </ul>
  );
}
