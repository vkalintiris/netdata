// The fields panel's placeholder: the names of the range and the values of the opened fields. The fields
// feature replaces it (inventory U15 to U19).

import { FieldMark } from '../../components/FieldMark';
import { ValueMenu } from '../../components/ValueMenu';
import { shortName } from '../../lib/fieldpath';
import { useAddress } from '../../state/store';
import { useLoadedCount } from '../../state/rows';
import { useStatsValues } from '../../state/stats';
import { useFieldNames } from '../../state/fieldnames';
import { PartLine } from './PartLine';

export function FieldsPlaceholder() {
  const { open } = useAddress();
  // The names of the range, asked once and shared with the query bar's completion.
  const fields = useFieldNames(true);
  const loadedCount = useLoadedCount();

  return (
    <div className="flex flex-col gap-2" data-testid="fields-probe">
      <div className="text-xs text-muted">
        {fields.parts > 0 ? `${fields.names.length} fields in ${fields.services} services${fields.truncated ? ' (cut: more exist)' : ''}` : 'fields'}
        <span data-testid="loaded-count"> · {loadedCount} loaded rows</span>
      </div>
      <PartLine view={fields} name="fields" />
      {open.map((key) => (
        <OpenedField key={key} fieldKey={key} />
      ))}
      <ul className="flex flex-col">
        {fields.names.slice(0, 40).map((f) => (
          <li key={f.key} className="flex items-center gap-1" title={f.key}>
            <FieldMark path={f.key} />
            <ValueMenu fieldKey={f.key}>
              <button type="button" className="min-w-0 flex-1 truncate text-left">{shortName(f.key)}</button>
            </ValueMenu>
            <span className="text-xs text-muted tabular-nums">{f.services}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** One opened field: its values travel in the question's one `stats` request, or one of its own if opened later. */
function OpenedField({ fieldKey }: { fieldKey: string }) {
  const v = useStatsValues(fieldKey);
  const d = v.data;
  return (
    <div data-testid="opened-field" className="flex flex-col gap-1">
      <div className="font-medium">{shortName(fieldKey)}</div>
      {d?.countable && d.uncountableParts > 0 ? (
        <div className="text-xs text-amber-700 dark:text-amber-300">
          counted in {v.parts - d.uncountableParts} of {v.parts} parts' files; incomplete
        </div>
      ) : null}
      {d?.countable ? (
        <ul className="text-xs">
          {d.values.slice(0, 5).map(([val, n]) => (
            <li key={String(val)} className="flex justify-between gap-2">
              <ValueMenu fieldKey={fieldKey} value={val}>
                <button type="button" className="truncate text-left">{val ?? 'no value'}</button>
              </ValueMenu>
              <span className="tabular-nums">{n}</span>
            </li>
          ))}
          <li className="flex justify-between gap-2 text-muted">
            <span>no value</span>
            <span className="tabular-nums">{d.null}</span>
          </li>
        </ul>
      ) : d && !d.countable ? (
        <div className="text-xs text-muted">at least {d.distinct_at_least} distinct values</div>
      ) : null}
      <PartLine view={v} name="values" />
    </div>
  );
}
