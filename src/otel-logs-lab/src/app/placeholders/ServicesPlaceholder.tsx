// The placeholder of "services at a glance" (design 3.11): the services of the range with their counts.
// The services feature replaces it (inventory U43).

import { useMemo } from 'react';
import { statsSpec } from '../../api/parts';
import { useParts } from '../../api/useParts';
import type { StatsRequest } from '../../api/wire';
import { useQuery } from '../../state/query';
import { PartLine } from './PartLine';

const KEY = 'resource.attributes.service.name';

export function ServicesPlaceholder() {
  const query = useQuery();
  const request = useMemo<StatsRequest>(() => ({ op: 'stats', query, values: [{ key: KEY }] }), [query]);
  const v = useParts(statsSpec, request);
  const section = v.data?.values.find((x) => x.key === KEY);
  return (
    <div className="p-3" data-testid="services-probe">
      <div className="mb-1 font-semibold">Services</div>
      <PartLine view={v} name="services" />
      {section?.countable ? (
        <table className="mt-2 text-sm">
          <tbody>
            {section.values.map(([name, n]) => (
              <tr key={String(name)}>
                <td className="pr-4">{name ?? 'no name'}</td>
                <td className="text-right tabular-nums">{n.toLocaleString('en-US')}</td>
              </tr>
            ))}
            {section.null > 0 ? (
              <tr>
                <td className="pr-4 italic text-muted">no name</td>
                <td className="text-right tabular-nums">{section.null.toLocaleString('en-US')}</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}
