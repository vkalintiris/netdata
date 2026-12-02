// The fields panel (design 3.4): pinned fields first, then, by a switch at the top, the fields of the loaded
// rows or all fields in the files of the range (a typed filter searches both). A field is listed once: pinned fields are left out of the lists below. An opened
// field shows its values where the user opened it. Opened fields count their values through the question's
// shared `stats` request; closed fields ask nothing; the names of the range are asked only while their
// section is shown. The panel is one scroll area: the frame's, which the long list scrolls with.

import { useCallback, useId, useMemo, useState, type ReactNode } from 'react';
import { num, plural } from '../../lib/coverage';
import { matchesTerm, shortName } from '../../lib/fieldpath';
import { useFieldNames } from '../../state/fieldnames';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { useFrozenAt } from '../../state/live';
import { pinsOf } from '../../state/pins';
import { useLoadedRowsSelector } from '../../state/rows';
import { useStatsCoordinator } from '../../state/stats';
import { useAddress } from '../../state/store';
import { AllFields } from './AllFields';
import { usePanelActions, type PanelActions } from './actions';
import { FieldRow } from './FieldRow';
import { percent, placeOf, sameSummary, selectSummary, type LoadedSummary, type Place } from './model';
import { OpenedValues } from './OpenedValues';

/** Fields of the loaded rows shown before "show all". */
const LOADED_FIRST = 30;

const FIELDS_KEYS: readonly Shortcut[] = [
  { keys: ['ArrowUp', 'ArrowDown', 'Home', 'End'], label: 'Move between fields', scope: 'fields' },
  { keys: ['Enter'], label: 'Open or close the field', scope: 'fields' },
];

export function FieldsPanel() {
  useShortcuts(FIELDS_KEYS);
  const { pin, open } = useAddress();
  const summary = useLoadedRowsSelector(selectSummary, sameSummary);
  // Reads the names if someone asked for them; asks nothing by itself.
  const names = useFieldNames(false);
  const [term, setTerm] = useState('');
  const [view, setView] = useFieldsView();
  const [clicked, setClicked] = useState<Readonly<Record<string, Place>>>({});
  const onOpen = useCallback((p: string, from: Place) => setClicked((c) => ({ ...c, [p]: from })), []);
  const actions = usePanelActions(onOpen);

  const loadedShare = useMemo(() => new Map(summary.fields.map(([p, n]) => [p, n])), [summary]);
  const named = useMemo(() => new Set(names.names.map((n) => n.key)), [names.names]);
  const pins = useMemo(() => pinsOf(pin, (p) => loadedShare.has(p) || named.has(p)), [pin, loadedShare, named]);
  const pinned = useMemo(() => new Set(pins.shown), [pins]);
  const showAll = view === 'all' || term.trim() !== '';
  const showLoaded = view === 'loaded';
  // While a filter is typed, pinned fields obey it like the lists below.
  const t = term.trim();
  const pinsShown = t === '' ? pins.shown : pins.shown.filter((p) => matchesTerm(p, t));
  const pinsAbsent = t === '' ? pins.absent : pins.absent.filter((p) => matchesTerm(p, t));

  const places = useMemo(() => {
    const loaded = showLoaded ? new Set(loadedShare.keys()) : new Set<string>();
    const all = showAll ? named : null;
    return new Map(open.map((p) => [p, placeOf(p, { pinned, loaded, all, clicked: clicked[p] })]));
  }, [open, pinned, loadedShare, named, showAll, showLoaded, clicked]);
  const openLoaded = useMemo(() => new Set(open.filter((p) => places.get(p) === 'loaded')), [open, places]);
  const openAll = useMemo(() => new Set(open.filter((p) => places.get(p) === 'all')), [open, places]);
  const openElsewhere = open.filter((p) => places.get(p) === 'opened');

  const searchId = useId();

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="fields-panel">
      <div className="flex flex-col gap-1">
        <label htmlFor={searchId} className="sr-only">
          Filter fields by name
        </label>
        <input
          id={searchId}
          type="search"
          value={term}
          onChange={(e) => setTerm(e.target.value)}
          placeholder="Filter fields by name"
          className="w-full min-w-0 rounded border border-line bg-bg px-2 py-1 text-sm"
          data-testid="fields-filter"
        />
        <div className="flex overflow-hidden rounded border border-line text-xs" role="group" aria-label="Fields listed" data-testid="fields-view">
          {(['loaded', 'all'] as const).map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={view === v}
              className={`min-w-0 flex-1 truncate px-2 py-0.5 ${view === v ? 'bg-accent text-accent-fg' : ''}`}
              onClick={() => setView(v)}
              title={v === 'loaded' ? 'The fields of the rows the list has loaded, with their share' : 'Every field name in the files of the range'}
            >
              {v === 'loaded' ? 'Loaded rows' : 'All of the range'}
            </button>
          ))}
        </div>
      </div>

      <Section title="Pinned" testid="pinned-section">
        <FrozenLine opened={open} />
        {pinsShown.map((p) => (
          <ListedField key={p} path={p} from="pinned" actions={actions} summary={summary} share={loadedShare.get(p) ?? 0} showValues={actions.isOpen(p)} />
        ))}
        {t !== '' && pins.shown.length > 0 && pinsShown.length === 0 ? (
          <div className="text-xs text-muted" data-testid="pins-filtered">
            No pinned field matches “{t}”.
          </div>
        ) : null}
        {pinsAbsent.length > 0 ? (
          <div className="text-xs text-muted" data-testid="pins-absent">
            Also pinned, not in this range: {pinsAbsent.map(shortName).join(', ')}.
          </div>
        ) : null}
        {openElsewhere.length > 0 ? (
          <div className="flex flex-col" data-testid="opened-elsewhere">
            <div className="text-xs text-muted">Opened, not in the lists below:</div>
            {openElsewhere.map((p) => (
              <ListedField key={p} path={p} from="opened" actions={actions} summary={summary} share={loadedShare.get(p) ?? 0} showValues />
            ))}
          </div>
        ) : null}
      </Section>

      {showLoaded ? <LoadedFields summary={summary} term={term} actions={actions} hidden={pinned} openHere={openLoaded} /> : null}

      {showAll ? (
        <Section title="All fields in the files of the range" testid="all-section">
          <AllFields term={term} actions={actions} hidden={pinned} openHere={openAll} />
        </Section>
      ) : null}
    </div>
  );
}

type FieldsView = 'loaded' | 'all';
const VIEW_KEY = 'otel-logs-lab.fields.view';

/** Which list the panel shows, kept in this browser so that it survives a reload. */
function useFieldsView(): [FieldsView, (v: FieldsView) => void] {
  const [view, setView] = useState<FieldsView>(() => {
    try {
      return localStorage.getItem(VIEW_KEY) === 'all' ? 'all' : 'loaded';
    } catch {
      return 'loaded';
    }
  });
  const set = useCallback((v: FieldsView) => {
    setView(v);
    try {
      localStorage.setItem(VIEW_KEY, v);
    } catch {
      // A per-viewer convenience: without storage it lasts until the page closes.
    }
  }, []);
  return [view, set];
}

function Section({ title, testid, children }: { title: ReactNode; testid: string; children: ReactNode }) {
  const id = useId();
  return (
    <section className="flex min-w-0 flex-col gap-1" aria-labelledby={id} data-testid={testid}>
      <h2 id={id} className="text-xs font-semibold uppercase tracking-wide text-muted">
        {title}
      </h2>
      {children}
    </section>
  );
}

/** A field of the pinned or loaded rows' lists, with its values under it when it is open there. */
function ListedField({
  path,
  from,
  actions,
  summary,
  share,
  showValues,
}: {
  path: string;
  from: Place;
  actions: PanelActions;
  summary: LoadedSummary;
  share: number;
  showValues: boolean;
}) {
  return (
    <div className="flex min-w-0 flex-col" role={from === 'loaded' ? 'listitem' : undefined}>
      <FieldRow
        path={path}
        open={actions.isOpen(path)}
        pinned={actions.isPinned(path)}
        onToggleOpen={() => actions.toggleOpen(path, from)}
        onTogglePin={() => actions.togglePin(path)}
        {...(summary.n > 0 ? { info: percent(share, summary.n), infoTitle: `in ${num(share)} of the ${plural(summary.n, 'loaded row')}` } : {})}
      />
      {showValues ? <OpenedValues fieldKey={path} /> : null}
    </div>
  );
}

/**
 * Live mode: the opened fields' counts are held and counted again on demand over the window live mode slid
 * to (design 3.8). Only those fields are asked; the chart and the list do not move.
 */
function FrozenLine({ opened }: { opened: readonly string[] }) {
  const frozen = useFrozenAt();
  const coordinator = useStatsCoordinator();
  const refresh = useCallback(() => coordinator.refreshValues(opened), [coordinator, opened]);
  if (frozen === null || opened.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs text-muted" data-testid="frozen-line">
      <span>Counts held while live; rows keep arriving.</span>
      <button type="button" className="rounded border border-line px-1.5 leading-5 hover:bg-bg" onClick={refresh}>
        Refresh counts
      </button>
    </div>
  );
}

function LoadedFields({
  summary,
  term,
  actions,
  hidden,
  openHere,
}: {
  summary: LoadedSummary;
  term: string;
  actions: PanelActions;
  hidden: ReadonlySet<string>;
  openHere: ReadonlySet<string>;
}) {
  const [all, setAll] = useState(false);
  const t = term.trim();
  const fields = summary.fields.filter(([p]) => !hidden.has(p) && (t === '' || matchesTerm(p, t)));
  // An opened field stays in view even past the first ones.
  const shown = all ? fields : fields.filter(([p], i) => i < LOADED_FIRST || openHere.has(p));
  const title = summary.n > 0 ? `Fields of the ${plural(summary.n, 'loaded row')}` : 'Fields of the loaded rows';
  return (
    <Section title={title} testid="loaded-section">
      {summary.n === 0 ? <div className="text-xs text-muted">No rows are loaded yet.</div> : null}
      {summary.n > 0 ? (
        <div className="text-xs text-muted">
          Share of the {plural(summary.n, 'loaded row')} that carry each field; not the whole range.
          {hidden.size > 0 ? ' Pinned fields are listed above.' : ''}
        </div>
      ) : null}
      <div role="list" aria-label={title} className="flex flex-col">
        {shown.map(([p, n]) => (
          <ListedField key={p} path={p} from="loaded" actions={actions} summary={summary} share={n} showValues={openHere.has(p)} />
        ))}
      </div>
      {fields.length > shown.length ? (
        <button type="button" className="self-start text-xs text-accent underline" onClick={() => setAll(true)}>
          Show all {num(fields.length)}
        </button>
      ) : null}
      {t !== '' && summary.n > 0 && fields.length === 0 ? <div className="text-xs text-muted">No other field of the loaded rows matches “{t}”.</div> : null}
    </Section>
  );
}
