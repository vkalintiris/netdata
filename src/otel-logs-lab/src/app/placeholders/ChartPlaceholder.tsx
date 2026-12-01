// The chart's placeholder: the statistics as numbers while parts arrive. The chart feature replaces it
// (inventory U10 to U14).

import { useMemo } from 'react';
import { shortKey, statsSpec } from '../../api/parts';
import { useParts } from '../../api/useParts';
import type { StatsRequest } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { gridFor } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useAddress } from '../../state/store';
import { PartLine } from './PartLine';
import { LEVEL_VALUES } from '../../lib/level';

export function ChartPlaceholder() {
  const query = useQuery();
  const { zone, by } = useAddress();
  const grid = gridFor(query, 120, zone);
  const request = useMemo<StatsRequest>(
    () => ({ op: 'stats', query, timeline: { step: grid.step, origin: grid.origin, by } }),
    [query, grid.step, grid.origin, by],
  );
  const v = useParts(statsSpec, request);
  const buckets = v.data?.timeline?.buckets ?? [];
  const total = buckets.reduce((s, b) => s + b.count, 0);
  const perValue = new Map<string | null, number>();
  for (const b of buckets) for (const [val, n] of b.by ?? []) perValue.set(val, (perValue.get(val) ?? 0) + n);

  return (
    <div data-testid="chart-probe" data-question={v.key ? shortKey(v.key) : ''} data-total={v.data ? total : ''} data-request={JSON.stringify(request)}>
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
