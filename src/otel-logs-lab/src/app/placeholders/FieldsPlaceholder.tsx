// The fields panel's placeholder: the names of the range and the values of the opened fields. The fields
// feature replaces it (inventory U15 to U19).

import { useMemo } from 'react';
import { fieldsSpec, statsSpec } from '../../api/parts';
import { useParts } from '../../api/useParts';
import type { FieldsRequest, StatsRequest } from '../../api/wire';
import { FieldMark } from '../../components/FieldMark';
import { ValueMenu } from '../../components/ValueMenu';
import { shortName } from '../../lib/fieldpath';
import { useQuery } from '../../state/query';
import { useAddress } from '../../state/store';
import { useLoadedCount } from '../../state/rows';
import { PartLine } from './PartLine';

const SERVICE_KEYS = ['resource.attributes.service.name', 'resource.attributes.service.namespace'];

export function FieldsPlaceholder() {
  const query = useQuery();
  const { open } = useAddress();
  // `fields` honours only the conditions on services (2.6); sending only those keeps it from re-asking.
  const services = useMemo(() => query.where.filter((c) => SERVICE_KEYS.includes(c.key)), [query.where]);
  const fieldsReq = useMemo<FieldsRequest>(
    () => ({ op: 'fields', after: query.after, before: query.before, limit: 500, ...(services.length > 0 ? { where: services } : {}) }),
    [query.after, query.before, services],
  );
  const fields = useParts(fieldsSpec, fieldsReq);
  const valuesReq = useMemo<StatsRequest | null>(
    () => (open.length > 0 ? { op: 'stats', query, values: open.map((key) => ({ key })) } : null),
    [query, open],
  );
  const values = useParts(statsSpec, valuesReq);
  const loadedCount = useLoadedCount();

  return (
    <div className="flex flex-col gap-2" data-testid="fields-probe">
      <div className="text-xs text-muted">
        {fields.data ? `${fields.data.fields.length} fields in ${fields.data.services} services` : 'fields'}
        <span data-testid="loaded-count"> · {loadedCount} loaded rows</span>
      </div>
      <PartLine view={fields} name="fields" />
      {open.length > 0 ? (
        <div className="flex flex-col gap-1">
          {(values.data?.values ?? []).map((v) => (
            <div key={v.key} data-testid="opened-field">
              <div className="font-medium">{shortName(v.key)}</div>
              {v.countable && v.uncountableParts > 0 ? (
                <div className="text-xs text-amber-700 dark:text-amber-300">
                  counted in {values.parts - v.uncountableParts} of {values.parts} parts' files; incomplete
                </div>
              ) : null}
              {v.countable ? (
                <ul className="text-xs">
                  {v.values.slice(0, 5).map(([val, n]) => (
                    <li key={String(val)} className="flex justify-between gap-2">
                      <ValueMenu fieldKey={v.key} value={val}>
                        <button type="button" className="truncate text-left">{val ?? 'no value'}</button>
                      </ValueMenu>
                      <span className="tabular-nums">{n}</span>
                    </li>
                  ))}
                  <li className="flex justify-between gap-2 text-muted">
                    <span>no value</span>
                    <span className="tabular-nums">{v.null}</span>
                  </li>
                </ul>
              ) : (
                <div className="text-xs text-muted">at least {v.distinct_at_least} distinct values</div>
              )}
            </div>
          ))}
          <PartLine view={values} name="values" />
        </div>
      ) : null}
      <ul className="flex flex-col">
        {(fields.data?.fields ?? []).slice(0, 40).map((f) => (
          <li key={f.path} className="flex items-center gap-1" title={f.path}>
            <FieldMark path={f.path} />
            <ValueMenu fieldKey={f.path}>
              <button type="button" className="min-w-0 flex-1 truncate text-left">{shortName(f.path)}</button>
            </ValueMenu>
            <span className="text-xs text-muted tabular-nums">{f.services}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
