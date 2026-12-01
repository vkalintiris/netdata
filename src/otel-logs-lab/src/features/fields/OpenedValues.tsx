// The values of an opened field (design 3.4, 2.4): exact counts from the question's shared `stats` request,
// "no value", the share of matching records that carry the field, the selected values marked, and the
// note that counts leave out the field's own conditions. A field whose values could not be counted in all
// or some files (`uncounted > 0`) says for how many records, and offers a search of its values and its
// distribution among the loaded rows.

import { useMemo, useState } from 'react';
import type { MergedValues } from '../../api/parts';
import { ValueMenu } from '../../components/ValueMenu';
import { useAddress } from '../../state/store';
import { num, plural } from '../../lib/coverage';
import { useFrozenAt } from '../../state/live';
import { formatSeconds } from '../../lib/time';
import { useQuestionTotal, useStatsValues, type SectionView } from '../../state/stats';
import { filterValues, hasConditionOn, percent, presenceWords, selectionOf, sharedWords, uncountedWords, valueLabel, type Selection } from './model';
import { PartStatus } from './PartStatus';
import { LoadedDistribution, ValueSearch } from './Uncountable';

/** Values shown at first and added per "show more". */
const FIRST = 10;
const MORE = 50;

type View = SectionView<MergedValues>;

function isDone(v: View): boolean {
  return v.state.kind === 'complete' || v.state.kind === 'incomplete';
}

function settled(v: View): boolean {
  const k = v.state.kind;
  return k === 'complete' || k === 'incomplete' || k === 'failed' || (k === 'counting' && v.state.waiting !== null);
}

/**
 * The field's section of the shared request, or in live mode the counts held at the time of freezing
 * (design 3.8). While frozen the section is not registered, so live polls do not re-count it; a refresh
 * (a new frozen time) registers it until its answer settles, then holds that.
 */
function useValuesView(fieldKey: string): { view: View; held: boolean; refreshing: boolean } {
  const frozen = useFrozenAt();
  const [hold, setHold] = useState<{ at: number; view: View } | null>(null);
  const fresh = frozen === null || hold?.at !== frozen;
  const live = useStatsValues(fresh ? fieldKey : null);
  if (frozen === null) {
    if (hold !== null) setHold(null);
    return { view: live, held: false, refreshing: false };
  }
  if (fresh && settled(live)) {
    setHold({ at: frozen, view: live });
    return { view: live, held: true, refreshing: false };
  }
  if (fresh) return { view: hold && !live.data ? hold.view : live, held: false, refreshing: true };
  return { view: hold!.view, held: true, refreshing: false };
}

export function OpenedValues({ fieldKey }: { fieldKey: string }) {
  const { view, held, refreshing } = useValuesView(fieldKey);
  const { zone } = useAddress();
  // The end of the window the held counts cover, not the moment of freezing: live rows since are not in them.
  const heldAt = held && view.window ? formatSeconds(view.window.before, zone, { date: false }) : undefined;
  // Registered with the values, so that without a chart the total travels in the same request.
  const page = useQuestionTotal();
  const d = view.data;
  // Values beyond the counted ones exist: offer a search of all of them.
  const searchable = d !== null && (!d.countable || d.uncounted > 0 || d.truncated);
  const uncountable = d !== null && (!d.countable || d.uncounted > 0);
  return (
    <div className="flex flex-col gap-1 border-l-2 border-line py-1 pl-2" data-testid="opened-values" data-key={fieldKey}>
      {refreshing ? <div className="text-xs text-muted">refreshing…</div> : null}
      {d?.countable ? (
        <Counted fieldKey={fieldKey} data={d} done={isDone(view)} held={held} heldAt={heldAt} pageTotal={page.done ? page.total : null} />
      ) : null}
      {d && !d.countable ? (
        <div className="text-xs" data-testid="distinct-at-least">
          {d.uncounted > 0
            ? `Cannot be counted: the ${plural(d.uncounted, 'matching record')} hold at least ${plural(d.distinct_at_least, 'distinct value')}.`
            : `Cannot be counted: at least ${plural(d.distinct_at_least, 'distinct value')}.`}
        </div>
      ) : null}
      <PartStatus
        view={view}
        issueKey={fieldKey}
        ownUncounted={false}
        shared={sharedWords(view.sharedWith, fieldKey)}
        controls={!held}
        testid="values-state"
      />
      {searchable ? <ValueSearch fieldKey={fieldKey} /> : null}
      {uncountable ? <LoadedDistribution fieldKey={fieldKey} /> : null}
    </div>
  );
}

function Counted({
  fieldKey,
  data,
  done,
  held,
  heldAt,
  pageTotal,
}: {
  fieldKey: string;
  data: Extract<MergedValues, { countable: true }>;
  done: boolean;
  held: boolean;
  heldAt: string | undefined;
  /** The page's total of matches when complete, else `null`. */
  pageTotal: number | null;
}) {
  const { w } = useAddress();
  const [term, setTerm] = useState('');
  const [shown, setShown] = useState(FIRST);
  const selection = useMemo(() => selectionOf(w, fieldKey), [w, fieldKey]);
  const ownFilter = hasConditionOn(w, fieldKey);
  // Records whose values were not counted are not known to carry the field.
  const carrying = Math.max(0, data.matches - data.null - data.uncounted);

  // "No value" is a value like the others; selected values the counts do not hold are still listed.
  const all = useMemo(() => {
    const list: (readonly [string | null, number])[] = data.values.slice();
    if (data.null > 0) list.push([null, data.null]);
    list.sort((a, b) => b[1] - a[1]);
    for (const v of selection.keys()) if (!list.some(([x]) => x === v)) list.push([v, 0]);
    return list;
  }, [data, selection]);
  const filtered = useMemo(() => filterValues(all, term), [all, term]);
  const visible = filtered.slice(0, shown);
  const partial = uncountedWords(data.uncounted, data.matches, data.distinctAtLeast);

  return (
    <div className="flex flex-col gap-1">
      <div className="text-xs" data-testid="presence">
        {presenceWords({ carrying, matches: data.matches, unknown: data.uncounted, ownFilter, done, pageTotal, held, ...(heldAt !== undefined ? { heldAt } : {}) })}
      </div>
      {ownFilter ? (
        <div className="text-xs text-muted" data-testid="own-filter-note">
          Counts ignore the filter on this field.
        </div>
      ) : null}
      {data.truncated ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="truncated-note">
          Not every value is listed: some parts of the range have more than 1,000 values, and their rarest values are
          left out. Search all its values below.
        </div>
      ) : null}
      {partial ? (
        <div className="text-xs text-amber-800 dark:text-amber-200" data-testid="partial-note">
          {partial}
        </div>
      ) : null}
      {all.length > FIRST ? (
        <input
          type="search"
          value={term}
          onChange={(e) => {
            setTerm(e.target.value);
            setShown(FIRST);
          }}
          placeholder="Filter the listed values"
          aria-label={`Filter the listed values of ${fieldKey}`}
          className="w-full min-w-0 rounded border border-line bg-bg px-1.5 py-0.5 text-xs"
        />
      ) : null}
      <ul className="flex flex-col" aria-label={`Values of ${fieldKey}`}>
        {visible.map(([value, count]) => (
          <ValueRow
            key={value === null ? '\u0000null' : `=${value}`}
            fieldKey={fieldKey}
            value={value}
            count={count}
            whole={data.matches}
            selected={selection.get(value) ?? null}
          />
        ))}
      </ul>
      {filtered.length === 0 && term !== '' ? <div className="text-xs text-muted">No value contains “{term}”.</div> : null}
      {filtered.length > visible.length ? (
        <button type="button" className="self-start text-xs text-accent underline" onClick={() => setShown((n) => n + MORE)}>
          Show more ({num(filtered.length - visible.length)} not shown)
        </button>
      ) : null}
    </div>
  );
}

const MARK: Record<Selection, { sign: string; words: string }> = {
  included: { sign: '✓', words: 'included' },
  excluded: { sign: '✕', words: 'excluded' },
};

function ValueRow({
  fieldKey,
  value,
  count,
  whole,
  selected,
}: {
  fieldKey: string;
  value: string | null;
  count: number;
  whole: number;
  selected: Selection | null;
}) {
  // The bar is the share of the matching records that have this value. A record with several values counts
  // under each, so bars are not parts of one whole and nothing is derived by subtraction.
  const width = whole > 0 ? Math.min(100, (count / whole) * 100) : 0;
  const mark = selected ? MARK[selected] : null;
  return (
    <li className="relative flex min-w-0 items-center gap-1 text-xs" data-testid="value-row" data-selected={selected ?? ''}>
      <span aria-hidden className="absolute inset-y-0.5 left-0 rounded-sm bg-accent/15" style={{ width: `${width}%` }} />
      <span className="relative w-3 shrink-0 text-center" title={mark?.words}>
        {mark ? (
          <>
            <span aria-hidden>{mark.sign}</span>
            <span className="sr-only">{mark.words}</span>
          </>
        ) : null}
      </span>
      <ValueMenu fieldKey={fieldKey} value={value} fieldActions={false}>
        <button
          type="button"
          className={`relative min-w-0 flex-1 truncate text-left focus-visible:outline-2 focus-visible:outline-accent ${value === null ? 'italic text-muted' : ''}`}
          title={valueLabel(fieldKey, value)}
        >
          {valueLabel(fieldKey, value)}
        </button>
      </ValueMenu>
      <span className="relative shrink-0 tabular-nums" title={`${percent(count, whole)} of the matching records`}>
        {num(count)}
      </span>
    </li>
  );
}
