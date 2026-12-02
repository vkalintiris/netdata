// A service's own chart by level, asked only while its row is expanded: a timeline of the stats
// coordinator under the page's conditions plus the service (`useStatsTimeline(timeline, also)`).

import { useMemo } from 'react';
import type { Condition } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { num } from '../../lib/coverage';
import { LEVEL_VALUES, lookOf } from '../../lib/level';
import { offsetSeconds } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useStatsTimeline } from '../../state/stats';
import { useAddress } from '../../state/store';
import { axisEnds, labelOf, levelColumns, SERVICE_KEY, servicesGrid, uncountedColumns } from './model';
import { Progress, type ProgressView } from './Progress';
import { StackedBars } from './Spark';

export const EXPANDED_PX = 132;
const CHART_W = 480;
const CHART_H = 56;

export function Expanded({ service, page }: { service: string | null; page?: ProgressView }) {
  const query = useQuery();
  const { zone } = useAddress();
  const timeline = useMemo(() => ({ ...servicesGrid(query, offsetSeconds(zone, query.before * 1000)), by: 'level' }), [query, zone]);
  const also = useMemo<Condition[]>(() => [{ key: SERVICE_KEY, op: 'in', values: [service] }], [service]);
  const v = useStatsTimeline(timeline, also);
  const model = useMemo(() => levelColumns(v.data, query), [v.data, query]);
  const done = v.state.kind === 'complete' || v.state.kind === 'incomplete';
  const notCounted = uncountedColumns(query, v.covered, done, model.columns);
  const label = labelOf(service);
  const ends = axisEnds(query, zone);

  const legend = LEVEL_VALUES.map((level) => {
    const values = model.series.get(level ?? 'none');
    const total = values ? values.reduce((a, b) => a + b, 0) : 0;
    return { level, values: values ?? [], total, color: lookOf(level).color };
  }).filter((x) => x.total > 0);

  return (
    <div role="cell" className="flex flex-col gap-1 px-7 pb-2" style={{ height: EXPANDED_PX }} data-testid="service-expanded">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs">
        <span className="font-semibold">{label} by level</span>
        {legend.map((l) => (
          <span key={l.level ?? 'none'} className="inline-flex items-center gap-1 tabular-nums" data-testid="service-level">
            <LevelMark level={l.level} withName /> {num(l.total)}
          </span>
        ))}
      </div>
      <StackedBars
        series={legend.map((l) => ({ color: l.color, values: l.values }))}
        totals={model.totals}
        notCounted={notCounted}
        width={CHART_W}
        height={CHART_H}
        label={`${label}: records by level over the range`}
      />
      <div className="flex justify-between text-[10px] tabular-nums text-muted" style={{ width: CHART_W }} data-testid="service-expanded-axis">
        <span>{ends.start}</span>
        <span>{ends.end}</span>
      </div>
      <Progress view={v} window={query} hasData={v.data !== null} issueKey="level" testid="service-expanded-line" except={page ? [page] : undefined} />
    </div>
  );
}
