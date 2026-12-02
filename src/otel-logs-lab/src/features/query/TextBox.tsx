// The free-text box (design 2.1, 3.2): text over values, never over field names, with its two switches
// (body or all fields; contains or whole value) and one line that says what is searched.

import { useState } from 'react';
import type { TextQuery } from '../../api/wire';
import { Info } from '../../components/Info';
import { Truncate } from '../../components/Truncate';
import { leaveBoxForList } from '../page/useKeyboard';
import { useShortcuts, type Shortcut } from '../../state/keys';

type Scope = TextQuery['scope'];
type Match = TextQuery['match'];

/** What the box searches, in one short line. */
export function describeText(value: string, scope: Scope, match: Match): string {
  const shown = value ? `“${value}”` : 'text';
  const where = scope === 'body' ? 'the body' : 'every field';
  return match === 'contains'
    ? `Searches ${where} for ${shown}, ignoring case: slower over long ranges.`
    : `Searches ${where} for a value that is exactly ${shown}: fast.`;
}

/** What the line leaves out, behind the info mark beside it. */
export const TEXT_DETAILS =
  'Only values are searched, never field names. A body sent as JSON text is stored as its fields, so a piece of that text is not found. "Contains" reads the records themselves; "Whole value" looks each value up.';

function Switch<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: [T, string][]; onChange: (v: T) => void }) {
  return (
    <div className="flex overflow-hidden rounded border border-line" role="group" aria-label={label}>
      {options.map(([v, words]) => (
        <button
          key={v}
          type="button"
          aria-pressed={value === v}
          className={`whitespace-nowrap px-1.5 py-0.5 ${value === v ? 'bg-accent text-accent-fg' : ''}`}
          onClick={() => onChange(v)}
        >
          {words}
        </button>
      ))}
    </div>
  );
}

const TEXT_KEYS: readonly Shortcut[] = [
  { keys: ['Enter'], label: 'Search the text', scope: 'text' },
  { keys: ['Escape'], label: 'Undo the typing; again: go to the list', scope: 'text' },
];

export function TextBox({
  text,
  scope,
  match,
  setText,
  searched,
  refused,
}: {
  text: string;
  scope: Scope;
  match: Match;
  setText: (t: Partial<TextQuery>) => void;
  searched: boolean;
  refused: string | null;
}) {
  useShortcuts(TEXT_KEYS);
  const [draft, setDraft] = useState<string | null>(null);
  // With no text applied the switches change no question, so they wait here instead of adding history steps.
  const [pending, setPending] = useState<{ scope?: Scope; match?: Match }>({});
  const value = draft ?? text;
  const dirty = draft !== null && draft.trim() !== text;
  const shownScope = text === '' ? (pending.scope ?? scope) : scope;
  const shownMatch = text === '' ? (pending.match ?? match) : match;
  const apply = () => {
    const v = value.trim();
    setText(v === '' ? { value: '' } : { value: v, scope: shownScope, match: shownMatch });
    setDraft(null);
    setPending({});
  };
  const switchTo = (patch: { scope?: Scope; match?: Match }) => {
    if (text === '') setPending((p) => ({ ...p, ...patch }));
    else setText(patch);
  };
  return (
    <div className="flex min-w-0 flex-col gap-1" data-testid="text-box">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <input
          data-testid="query-text"
          aria-label="Free text"
          aria-describedby="query-text-says"
          aria-invalid={refused !== null}
          className={`min-w-48 flex-1 rounded border bg-panel px-2 py-0.5 ${refused ? 'border-red-600' : 'border-line'}`}
          placeholder={shownScope === 'all' ? 'Search the values of all fields' : 'Search the body'}
          value={value}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              apply();
            } else if (e.key === 'Escape') {
              e.preventDefault();
              if (draft !== null) setDraft(null);
              else leaveBoxForList();
            }
          }}
        />
        {/* Always present, so that the bar does not reflow as the text changes. */}
        <button type="button" disabled={!dirty} className="rounded border border-line px-2 py-0.5 disabled:opacity-50" onClick={apply}>
          Search
        </button>
        <button
          type="button"
          disabled={text === '' && draft === null}
          className="rounded border border-line px-2 py-0.5 disabled:opacity-50"
          aria-label="Clear the free text"
          onClick={() => {
            if (text !== '') setText({ value: '' });
            setDraft(null);
          }}
        >
          Clear
        </button>
        {searched && text !== '' ? (
          <span className="rounded bg-amber-100 px-1 text-[10px] text-amber-900 dark:bg-amber-900 dark:text-amber-100" title="slower over long ranges">
            searched
          </span>
        ) : null}
        <Switch<Scope> label="Search in" value={shownScope} options={[['body', 'Body'], ['all', 'All fields']]} onChange={(v) => switchTo({ scope: v })} />
        <Switch<Match> label="Match" value={shownMatch} options={[['contains', 'Contains'], ['equals', 'Whole value']]} onChange={(v) => switchTo({ match: v })} />
      </div>
      {refused ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300" data-testid="text-refused">
          The plugin refused the free text: {refused}
        </span>
      ) : null}
      <div className="flex min-w-0 items-center gap-1.5">
        <p id="query-text-says" className="min-w-0 text-xs text-muted" data-testid="text-says">
          <Truncate text={describeText(value.trim(), shownScope, shownMatch)} />
        </p>
        <Info label="About the free text">{TEXT_DETAILS}</Info>
      </div>
    </div>
  );
}
