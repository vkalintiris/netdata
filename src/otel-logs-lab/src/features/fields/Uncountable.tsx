// What a field that cannot be counted offers instead (design 3.4): a search of its values through
// `suggest`, and its distribution among the loaded rows, labelled as such (rule 4).

import { useEffect, useMemo, useState } from 'react';
import { useSuggest } from '../../api/suggest';
import type { SuggestRequest } from '../../api/wire';
import { ValueMenu } from '../../components/ValueMenu';
import { formatSeconds, zoneLabel } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useLoadedRowsSelector, type LoadedRow, type LoadedRows } from '../../state/rows';
import { useAddress } from '../../state/store';
import { num } from '../../lib/coverage';
import { loadedValues, missingWords, percent, sameLoadedValues, type LoadedValues } from './model';

export const SUGGEST_DEBOUNCE_MS = 250;
const SUGGEST_LIMIT = 50;
const LOADED_SHOWN = 10;

export function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setV(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return v;
}

/** Values of the key containing a term, newest files first; answers to an older term are dropped. */
export function ValueSearch({ fieldKey }: { fieldKey: string }) {
  const [term, setTerm] = useState('');
  const asked = useDebounced(term.trim(), SUGGEST_DEBOUNCE_MS);
  const query = useQuery();
  const { zone } = useAddress();
  const request = useMemo<SuggestRequest | null>(
    () =>
      asked === ''
        ? null
        : {
            op: 'suggest',
            after: query.after,
            before: query.before,
            ...(query.tenant !== undefined ? { tenant: query.tenant } : {}),
            key: fieldKey,
            term: asked,
            limit: SUGGEST_LIMIT,
          },
    [asked, query.after, query.before, query.tenant, fieldKey],
  );
  const v = useSuggest(request);
  const typing = term.trim() !== asked;
  const s = v.state;
  const from = v.completeFrom !== null ? `${formatSeconds(v.completeFrom, zone)} ${zoneLabel(zone, v.completeFrom * 1000)}` : null;
  const lines: string[] = [];
  let action: { label: string; run: () => void } | null = null;
  if (s.kind === 'failed' && !v.searching) {
    lines.push(`search failed: ${s.message}`);
    action = { label: 'Try again', run: v.retry };
  } else if (v.searching) lines.push(from ? `still searching older files (complete from ${from})` : 'searching…');
  else if (v.hasMore && from) {
    lines.push(`searched the files from ${from} on`);
    action = { label: 'Search older files', run: v.continue };
  } else if (v.completeFrom !== null && v.values.length === 0) lines.push(`no value contains “${asked}”`);
  if (v.full) lines.push('more values match: type more');
  const missing = missingWords(v.issues);
  if (missing) lines.push(missing);
  return (
    <div className="flex flex-col gap-1" data-testid="value-search">
      <input
        type="search"
        value={term}
        onChange={(e) => setTerm(e.target.value)}
        placeholder="Search all its values"
        aria-label={`Search all the values of ${fieldKey} in the range`}
        className="w-full min-w-0 rounded border border-line bg-bg px-1.5 py-0.5 text-xs"
      />
      {request && !typing ? (
        <div className="text-xs text-muted" data-testid="suggest-state" data-state={s.kind}>
          {lines.map((l, i) => (
            <p key={i}>{l}</p>
          ))}
          {action ? (
            <button type="button" className="rounded border border-line px-1.5" onClick={action.run}>
              {action.label}
            </button>
          ) : null}
        </div>
      ) : null}
      {request && !typing && v.values.length > 0 ? (
        <ul className="flex flex-col text-xs" aria-label={`Values of ${fieldKey} containing ${asked}`}>
          {v.values.map(({ value, cut }) => (
            <li key={value} className="min-w-0">
              {cut ? (
                // Only the start of longer values: no record has it as its value, so it can only be copied.
                <ValueMenu fieldKey={fieldKey} value={value} actions="copy">
                  <button type="button" className="flex w-full min-w-0 gap-1 text-left focus-visible:outline-2 focus-visible:outline-accent" title={`${value}…`}>
                    <span className="min-w-0 flex-1 truncate">{value}…</span>
                    <span className="shrink-0 text-muted">start of longer values</span>
                  </button>
                </ValueMenu>
              ) : (
                <ValueMenu fieldKey={fieldKey} value={value} fieldActions={false}>
                  <button type="button" className="w-full truncate text-left focus-visible:outline-2 focus-visible:outline-accent" title={value}>
                    {value === '' ? '(empty)' : value}
                  </button>
                </ValueMenu>
              )}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

// One summary per list of rows and key: the store re-runs selectors on every publish.
const cache = new WeakMap<readonly LoadedRow[], Map<string, LoadedValues>>();

function loadedValuesCached(rows: readonly LoadedRow[], key: string): LoadedValues {
  let m = cache.get(rows);
  if (!m) cache.set(rows, (m = new Map()));
  let v = m.get(key);
  if (!v) m.set(key, (v = loadedValues(rows, key)));
  return v;
}

/** The field's values among the loaded rows; not the range's counts, and said so. */
export function LoadedDistribution({ fieldKey }: { fieldKey: string }) {
  const select = useMemo(() => (s: LoadedRows) => loadedValuesCached(s.rows, fieldKey), [fieldKey]);
  const d = useLoadedRowsSelector(select, sameLoadedValues);
  if (d.n === 0) return <div className="text-xs text-muted">No rows are loaded.</div>;
  const top = d.values.slice(0, LOADED_SHOWN);
  return (
    <div className="flex flex-col gap-0.5" data-testid="loaded-distribution">
      <div className="text-xs font-medium">Among the {num(d.n)} loaded rows (not the whole range)</div>
      <ul className="flex flex-col text-xs">
        {top.map(([value, n]) => (
          <li key={value} className="flex min-w-0 items-center gap-1">
            <ValueMenu fieldKey={fieldKey} value={value} fieldActions={false}>
              <button type="button" className="min-w-0 flex-1 truncate text-left focus-visible:outline-2 focus-visible:outline-accent" title={value}>
                {value === '' ? '(empty)' : value}
              </button>
            </ValueMenu>
            <span className="shrink-0 tabular-nums" title={`in ${num(n)} of the ${num(d.n)} loaded rows`}>
              {num(n)} · {percent(n, d.n)}
            </span>
          </li>
        ))}
        <li className="flex items-center gap-1 text-muted">
          <ValueMenu fieldKey={fieldKey} value={null} fieldActions={false}>
            <button type="button" className="min-w-0 flex-1 truncate text-left italic">no value</button>
          </ValueMenu>
          <span className="shrink-0 tabular-nums">
            {num(d.none)} · {percent(d.none, d.n)}
          </span>
        </li>
      </ul>
      {d.values.length > LOADED_SHOWN ? (
        <div className="text-xs text-muted">and {num(d.values.length - LOADED_SHOWN)} other values in the loaded rows</div>
      ) : null}
    </div>
  );
}
