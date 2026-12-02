// "1/3" beside a field of all fields: which services carry it, on hover and to a screen reader. The names
// are counted only when the mark is hovered or focused: the service names of the records that have a value
// of the field, through the question's stats coordinator.

import { useState } from 'react';
import type { MergedValues } from '../../api/parts';
import type { Condition } from '../../api/wire';
import { Tooltip } from '../../components/ui/Tooltip';
import { num } from '../../lib/coverage';
import { useStatsValues } from '../../state/stats';
import { SERVICE_NAME } from './model';

/** Names shown in the tooltip before "and N more". */
const NAMES_SHOWN = 8;

/** The records that have a value of the field. */
export const hasValue = (key: string): Condition[] => [{ key, op: 'not_in', values: [null] }];

/** The words of the tooltip: the count, then the services when counted. */
export function servicesOfWords(long: string, data: MergedValues | null, done: boolean): string {
  if (!data) return `${long}; finding which…`;
  if (!data.countable) return long;
  const names: string[] = [];
  let unnamed = false;
  for (const [v] of data.values) {
    if (v === null) unnamed = true;
    else names.push(v);
  }
  if (data.null > 0) unnamed = true;
  const all = [...names.slice(0, NAMES_SHOWN), ...(unnamed && names.length < NAMES_SHOWN ? ['records without a service name'] : [])];
  if (all.length === 0) return done ? `${long}; no matching record of the range carries it` : `${long}; finding which…`;
  const more = names.length - Math.min(names.length, NAMES_SHOWN);
  return `${long}: ${all.join(', ')}${more > 0 ? ` and ${num(more)} more` : ''}${done ? '' : ' (still counting)'}`;
}

export function ServicesMark({ fieldKey, short, long, every }: { fieldKey: string; short: string; long: string; every: boolean }) {
  const [asked, setAsked] = useState(false);
  // Nothing to find for the service name itself, or for a field every service carries.
  const lookup = asked && !every && fieldKey !== SERVICE_NAME;
  const view = useStatsValues(lookup ? SERVICE_NAME : null, lookup ? hasValue(fieldKey) : undefined);
  const done = view.state.kind === 'complete' || view.state.kind === 'incomplete';
  const words = lookup ? servicesOfWords(long, view.data, done) : long;
  return (
    <Tooltip content={words}>
      <span
        tabIndex={0}
        className="rounded-sm focus-visible:outline-2 focus-visible:outline-accent"
        onPointerEnter={() => setAsked(true)}
        onFocus={() => setAsked(true)}
        aria-label={words}
        data-testid="services-mark"
      >
        <span aria-hidden>{short}</span>
      </span>
    </Tooltip>
  );
}
