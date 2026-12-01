// The chart's placeholder: the statistics as numbers while parts arrive. The chart feature replaces it
// (inventory U10 to U14). Its timeline travels in the question's one `stats` request (`state/stats.ts`).

import { LevelMark } from '../../components/LevelMark';
import { LEVEL_VALUES } from '../../lib/level';
import { gridFor } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useStatsTimeline } from '../../state/stats';
import { useAddress } from '../../state/store';
import { PartLine } from './PartLine';

export function ChartPlaceholder() {
  const query = useQuery();
  const { zone, by } = useAddress();
  const grid = gridFor(query, 120, zone);
  const v = useStatsTimeline({ step: grid.step, origin: grid.origin, by });
  const buckets = v.data?.buckets ?? [];
  const total = buckets.reduce((s, b) => s + b.count, 0);
  const perValue = new Map<string | null, number>();
  for (const b of buckets) for (const [val, n] of b.by ?? []) perValue.set(val, (perValue.get(val) ?? 0) + n);
  const request = { op: 'stats', query, timeline: { step: grid.step, origin: grid.origin, by } };

  return (
    <div data-testid="chart-probe" data-question={v.question ?? ''} data-total={v.data ? total : ''} data-request={JSON.stringify(request)}>
      <div className="flex flex-wrap items-baseline gap-3">
        <span className="text-lg font-semibold tabular-nums" data-testid="chart-total">
          {v.data ? total.toLocaleString('en-US') : '–'}
        </span>
        <span className="text-xs text-muted">
          matches · step {grid.step} s · by {by}
        </span>
        {by === 'level'
          ? LEVEL_VALUES.map((l) => (
              <span key={l ?? 'none'} className="inline-flex items-center gap-1 text-xs tabular-nums">
                <LevelMark level={l} /> {perValue.get(l) ?? 0}
              </span>
            ))
          : null}
      </div>
      <PartLine view={v} name="chart" />
    </div>
  );
}
