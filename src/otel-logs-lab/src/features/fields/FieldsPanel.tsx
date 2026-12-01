// The fields panel (design 3.4): pinned fields and the opened ones first, then the fields of the loaded
// rows, then all fields in the files of the range. Opened fields count their values through the question's
// shared `stats` request; closed fields ask nothing; the names of the range are asked only while their
// section is shown.

import { useCallback, useId, useMemo, useState, type ReactNode } from 'react';
import { formatSeconds } from '../../lib/time';
import { matchesTerm, shortName } from '../../lib/fieldpath';
import { useFieldNames } from '../../state/fieldnames';
import { useLoadedRowsSelector } from '../../state/rows';
import { useAddress } from '../../state/store';
import { AllFields } from './AllFields';
import { usePanelActions, type PanelActions } from './actions';
import { FieldRow } from './FieldRow';
import { fieldsFreeze, useFieldsFrozen } from './frozen';
import { num, percent, pinsOf, plural, sameSummary, selectSummary, type LoadedSummary } from './model';
import { OpenedValues } from './OpenedValues';

/** Fields of the loaded rows shown before "show all". */
const LOADED_FIRST = 30;

export function FieldsPanel() {
  const { pin, open } = useAddress();
  const summary = useLoadedRowsSelector(selectSummary, sameSummary);
  // Reads the names if someone asked for them; asks nothing by itself.
  const names = useFieldNames(false);
  const [term, setTerm] = useState('');
  const [allShown, setAllShown] = useState(false);
  const [announce, setAnnounce] = useState('');

  const loadedShare = useMemo(() => new Map(summary.fields.map(([p, n]) => [p, n])), [summary]);
  const named = useMemo(() => new Set(names.names.map((n) => n.key)), [names.names]);
  const pins = useMemo(() => pinsOf(pin, (p) => loadedShare.has(p) || named.has(p)), [pin, loadedShare, named]);
  const shownDefaults = pins.isDefault ? pins.shown : pin;
  const base = usePanelActions(shownDefaults);
  const pinnedShown = new Set(pins.shown);
  const openedOnly = open.filter((p) => !pinnedShown.has(p));

  // Opening a field outside the first section shows its values there; say so without moving the focus.
  const actions = useMemo<PanelActions>(
    () => ({
      ...base,
      toggleOpen: (p) => {
        const opening = !base.isOpen(p);
        base.toggleOpen(p);
        setAnnounce(opening ? `${shortName(p)} opened: its values are shown under Pinned and opened.` : `${shortName(p)} closed.`);
      },
    }),
    [base],
  );

  const showAll = allShown || term.trim() !== '';
  const searchId = useId();

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="fields-panel">
      <div className="sr-only" aria-live="polite">
        {announce}
      </div>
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
      </div>

      <Section title="Pinned and opened" testid="pinned-section">
        <FrozenLine opened={open.length > 0} />
        {pins.shown.map((p) => (
          <PinnedField key={p} path={p} actions={actions} summary={summary} share={loadedShare.get(p) ?? 0} />
        ))}
        {pins.absent.length > 0 ? (
          <div className="text-xs text-muted" data-testid="pins-absent">
            Also pinned, not in this range: {pins.absent.map(shortName).join(', ')}.
          </div>
        ) : null}
        {openedOnly.map((p) => (
          <PinnedField key={p} path={p} actions={actions} summary={summary} share={loadedShare.get(p) ?? 0} />
        ))}
      </Section>

      <LoadedFields summary={summary} term={term} actions={actions} />

      <Section
        title="All fields in the files of the range"
        testid="all-section"
        collapsible={{ open: showAll, toggle: () => setAllShown((x) => !x), locked: term.trim() !== '' }}
      >
        {showAll ? <AllFields term={term} actions={actions} /> : null}
      </Section>
    </div>
  );
}

function Section({
  title,
  testid,
  children,
  collapsible,
}: {
  title: ReactNode;
  testid: string;
  children: ReactNode;
  collapsible?: { open: boolean; toggle: () => void; locked: boolean };
}) {
  const id = useId();
  return (
    <section className="flex min-w-0 flex-col gap-1" aria-labelledby={id} data-testid={testid}>
      <h2 id={id} className="text-xs font-semibold uppercase tracking-wide text-muted">
        {collapsible ? (
          <button
            type="button"
            aria-expanded={collapsible.open}
            disabled={collapsible.locked}
            onClick={collapsible.toggle}
            className="flex w-full items-center gap-1 text-left uppercase hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
          >
            <span aria-hidden className="w-3 text-center">
              {collapsible.open ? '▾' : '▸'}
            </span>
            {title}
          </button>
        ) : (
          title
        )}
      </h2>
      {children}
    </section>
  );
}

function PinnedField({ path, actions, summary, share }: { path: string; actions: PanelActions; summary: LoadedSummary; share: number }) {
  const open = actions.isOpen(path);
  return (
    <div className="flex min-w-0 flex-col">
      <FieldRow
        path={path}
        open={open}
        pinned={actions.isPinned(path)}
        onToggleOpen={() => actions.toggleOpen(path)}
        onTogglePin={() => actions.togglePin(path)}
        {...(summary.n > 0 ? { info: percent(share, summary.n), infoTitle: `in ${num(share)} of the ${num(summary.n)} loaded rows` } : {})}
      />
      {open ? <OpenedValues fieldKey={path} /> : null}
    </div>
  );
}

/** Live mode: the opened fields' counts are held at a time and refreshed on demand (design 3.8). */
function FrozenLine({ opened }: { opened: boolean }) {
  const frozen = useFieldsFrozen();
  const { zone } = useAddress();
  const refresh = useCallback(() => fieldsFreeze.set(Date.now()), []);
  if (frozen === null || !opened) return null;
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs text-muted" data-testid="frozen-line">
      <span>Counts as of {formatSeconds(Math.floor(frozen / 1000), zone, { date: false })}; live rows keep arriving.</span>
      <button type="button" className="rounded border border-line px-1.5 leading-5 hover:bg-bg" onClick={refresh}>
        Refresh counts
      </button>
    </div>
  );
}

function LoadedFields({ summary, term, actions }: { summary: LoadedSummary; term: string; actions: PanelActions }) {
  const [all, setAll] = useState(false);
  const t = term.trim();
  const fields = t === '' ? summary.fields : summary.fields.filter(([p]) => matchesTerm(p, t));
  const shown = all ? fields : fields.slice(0, LOADED_FIRST);
  const title = summary.n > 0 ? `Fields of the ${plural(summary.n, 'loaded row')}` : 'Fields of the loaded rows';
  return (
    <Section title={title} testid="loaded-section">
      {summary.n === 0 ? <div className="text-xs text-muted">No rows are loaded yet.</div> : null}
      {summary.n > 0 ? (
        <div className="text-xs text-muted">Share of the {plural(summary.n, 'loaded row')} that carry each field; not the whole range.</div>
      ) : null}
      <div role="list" aria-label={title} className="flex flex-col">
        {shown.map(([p, n]) => (
          <div role="listitem" key={p}>
            <FieldRow
              path={p}
              open={actions.isOpen(p)}
              pinned={actions.isPinned(p)}
              onToggleOpen={() => actions.toggleOpen(p)}
              onTogglePin={() => actions.togglePin(p)}
              info={percent(n, summary.n)}
              infoTitle={`in ${num(n)} of the ${num(summary.n)} loaded rows`}
            />
          </div>
        ))}
      </div>
      {fields.length > shown.length ? (
        <button type="button" className="self-start text-xs text-accent underline" onClick={() => setAll(true)}>
          Show all {num(fields.length)}
        </button>
      ) : null}
      {t !== '' && summary.n > 0 && fields.length === 0 ? <div className="text-xs text-muted">No field of the loaded rows matches “{t}”.</div> : null}
    </Section>
  );
}
