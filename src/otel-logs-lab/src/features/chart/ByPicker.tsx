// The chart's field (`by`): `level`, or any field of few values in the range. The field names come from the
// shared `fields` answer, asked only while the picker is open.

import { useState } from 'react';
import { FieldMark } from '../../components/FieldMark';
import { Popover, PopoverContent, PopoverTrigger } from '../../components/ui/Popover';
import { shortName } from '../../lib/fieldpath';
import { useFieldNames, type FieldName } from '../../state/fieldnames';
import { Truncate } from '../../components/Truncate';

const SHOWN = 40;

/** Fields a chart can break down by: not of many values (ids, messages). */
export function chartable(names: readonly FieldName[]): FieldName[] {
  return names.filter((n) => n.class !== 'high' && n.key !== 'level');
}

export function ByPicker({ by, onPick }: { by: string; onPick(by: string): void }) {
  const [open, setOpen] = useState(false);
  const [term, setTerm] = useState('');
  const names = useFieldNames(open);
  const found = chartable(term.trim() === '' ? names.names : names.search(term.trim(), 400)).slice(0, SHOWN);
  const pick = (key: string) => {
    onPick(key);
    setOpen(false);
    setTerm('');
  };
  const loading = names.state.kind === 'loading' || (names.state.kind === 'counting' && names.names.length === 0);

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className="rounded border border-line px-2 py-0.5 text-xs" aria-label={`Chart by ${shortName(by)}; change`} data-testid="chart-by">
        <span className="inline-flex max-w-[18rem] items-center gap-1">
          by <Truncate text={shortName(by)} from="start" inControl className="min-w-0" /> ▾
        </span>
      </PopoverTrigger>
      <PopoverContent label="Chart by">
        <div className="flex w-72 flex-col gap-1">
          <input
            autoFocus
            value={term}
            onChange={(e) => setTerm(e.target.value)}
            placeholder="Search fields of few values"
            aria-label="Search fields of few values"
            className="rounded border border-line bg-bg px-1 py-0.5"
            onKeyDown={(e) => {
              if (e.key === 'Enter' && found[0]) pick(found[0].key);
            }}
          />
          <ul className="max-h-64 overflow-auto" role="listbox" aria-label="Fields">
            <li>
              <button type="button" role="option" aria-selected={by === 'level'} className="w-full rounded px-1 text-left hover:bg-bg" onClick={() => pick('level')}>
                level <span className="text-xs text-muted">(fixed colours)</span>
              </button>
            </li>
            {found.map((n) => (
              <li key={n.key}>
                <button
                  type="button"
                  role="option"
                  aria-selected={by === n.key}
                  title={n.key}
                  className="flex w-full items-center gap-1 rounded px-1 text-left hover:bg-bg"
                  onClick={() => pick(n.key)}
                >
                  <FieldMark path={n.key} />
                  <Truncate text={n.short} from="start" inControl tip={false} className="flex-1" />
                  <span className="text-xs text-muted">in {n.services} services</span>
                </button>
              </li>
            ))}
          </ul>
          <p className="text-xs text-muted">
            {loading
              ? 'loading the fields of the range…'
              : names.state.kind === 'failed'
                ? `the field names could not be loaded: ${names.state.message}`
                : `fields of few values in the range${names.truncated ? '; the list may miss some' : ''}`}
          </p>
        </div>
      </PopoverContent>
    </Popover>
  );
}
