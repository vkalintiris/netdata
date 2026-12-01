// A service's own chart by level, asked only while its row is expanded. The stats coordinator asks every
// section under the page's one query, and this timeline needs the service as an added condition, so it is
// the one case that asks `stats` through `useParts` directly (see the report).

import { useMemo } from 'react';
import { statsSpec } from '../../api/parts';
import { useParts } from '../../api/useParts';
import type { StatsRequest } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { num } from '../../lib/coverage';
import { LEVEL_VALUES, lookOf } from '../../lib/level';
import { offsetSeconds } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useAddress } from '../../state/store';
import { serviceWhere } from './actions';
import { labelOf, levelColumns, servicesGrid, uncountedColumns } from './model';
import { Progress } from './Progress';
import { StackedBars } from './Spark';

export const EXPANDED_PX = 132;
const CHART_W = 480;
const CHART_H = 56;

export function Expanded({ service }: { service: string | null }) {
  const query = useQuery();
  const { zone } = useAddress();
  const request = useMemo<StatsRequest>(() => {
    const grid = servicesGrid(query, offsetSeconds(zone, query.before * 1000));
    return { op: 'stats', query: { ...query, where: serviceWhere(query.where, service) }, timeline: { ...grid, by: 'level' } };
  }, [query, zone, service]);
  const v = useParts(statsSpec, request);
  const timeline = v.data?.timeline ?? null;
  const model = useMemo(() => levelColumns(timeline, query), [timeline, query]);
  const done = v.state.kind === 'complete' || v.state.kind === 'incomplete';
  const notCounted = uncountedColumns(query, v.covered, done, model.columns);
  const label = labelOf(service);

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
      <Progress view={v} window={query} hasData={v.data !== null} issueKey="level" testid="service-expanded-line" />
    </div>
  );
}
