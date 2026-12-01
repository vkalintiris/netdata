// The list's placeholder: the first page of rows as plain text. The list feature replaces it
// (inventory U20 to U24).

import { useEffect, useMemo } from 'react';
import { rowsSpec, shortKey } from '../../api/parts';
import { useParts } from '../../api/useParts';
import { parseNanos, type Anchor, type RowsRequest } from '../../api/wire';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { precisionAmong } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useAddress } from '../../state/store';
import { openRecord } from '../../state/actions';
import { rowsStore } from '../../state/rows';
import { PartLine } from './PartLine';

function anchorOf(a: string | null): Anchor | undefined {
  if (a === null) return undefined;
  return a.startsWith('t:') ? { time: a.slice(2) } : { id: a };
}

export function ListPlaceholder() {
  const query = useQuery();
  const { order, anchor, zone } = useAddress();
  const request = useMemo<RowsRequest>(() => {
    const r: RowsRequest = { op: 'rows', query, limit: 50, direction: order === 'newest' ? 'backward' : 'forward' };
    const a = anchorOf(anchor);
    if (a) r.anchor = a;
    return r;
  }, [query, order, anchor]);
  const v = useParts(rowsSpec, request);
  const data = v.data;
  // Shares what the list holds with the rest of the page.
  useEffect(() => rowsStore().publishAcc(v.key, data), [v.key, data]);
  useEffect(() => () => rowsStore().clear(), []);
  const times = data?.rows.map((r) => parseNanos(r.t)) ?? [];

  return (
    <div className="p-2" data-testid="list-probe" data-question={v.key ? shortKey(v.key) : ''} data-rows={data?.rows.length ?? ''}>
      <PartLine view={v} name="list" />
      <ol className="mt-1 font-mono text-xs">
        {data?.rows.map((row, i) => {
          const res = data.resources[row.resource] ?? [];
          const service = res.find(([k]) => k === 'service.name')?.[1];
          const message = row.body ?? row.fields.slice(0, 4).map(([k, val]) => `${k}=${String(val)}`).join(' ');
          return (
            <li key={row.id} className="flex cursor-pointer gap-2 whitespace-nowrap hover:bg-panel" data-testid="row" onClick={() => openRecord(row.id)}>
              <TimeText ns={times[i]!} zone={zone} showZone={i === 0} precision={precisionAmong(times[i - 1], times[i]!, times[i + 1])} />
              <LevelMark level={row.level} />
              <span className="w-28 shrink-0 truncate">{service === undefined ? '(no service)' : String(service)}</span>
              <span className="truncate">{message.split('\n')[0]}</span>
            </li>
          );
        })}
      </ol>
      {v.hasMore && v.state.kind === 'complete' ? (
        <button type="button" className="mt-1 rounded border border-line px-1 text-xs" onClick={() => v.more()}>
          More
        </button>
      ) : null}
    </div>
  );
}
