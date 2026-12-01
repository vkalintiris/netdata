// The free-text box (design 2.1, 3.2): text over values, never over field names, with its two switches
// (body or all fields; contains or whole value) and a line that says what is searched.

import { useState } from 'react';
import type { TextQuery } from '../../api/wire';

type Scope = TextQuery['scope'];
type Match = TextQuery['match'];

/** What the box searches, in words; the page says it because the box cannot find everything. */
export function describeText(value: string, scope: Scope, match: Match): string {
  const shown = value ? `“${value}”` : 'the text';
  const what =
    match === 'contains'
      ? `${shown} inside ${scope === 'body' ? 'the body and the values of its fields' : 'the values of every field'}, ignoring case. This reads the records themselves: slower over long ranges.`
      : `${scope === 'body' ? 'a value of the body or of its fields' : 'a value of any field'} that is exactly ${shown}. This is a lookup in each field's values: fast.`;
  return `Looks for ${what} Field names are not searched. A body sent as JSON text is stored as its fields, so a piece of that text is not found.`;
}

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
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? text;
  const dirty = draft !== null && draft.trim() !== text;
  const apply = () => {
    setText({ value: value.trim() });
    setDraft(null);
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
          placeholder={scope === 'all' ? 'Search the values of all fields' : 'Search the body'}
          value={value}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              apply();
            } else if (e.key === 'Escape' && draft !== null) {
              e.preventDefault();
              setDraft(null);
            }
          }}
        />
        {dirty ? (
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={apply}>
            Search
          </button>
        ) : null}
        {text !== '' ? (
          <button
            type="button"
            className="rounded border border-line px-2 py-0.5"
            aria-label="Clear the free text"
            onClick={() => {
              setText({ value: '' });
              setDraft(null);
            }}
          >
            Clear
          </button>
        ) : null}
        {searched && text !== '' ? (
          <span className="rounded bg-amber-100 px-1 text-[10px] text-amber-900 dark:bg-amber-900 dark:text-amber-100" title="slower over long ranges">
            searched
          </span>
        ) : null}
        <Switch<Scope> label="Search in" value={scope} options={[['body', 'Body'], ['all', 'All fields']]} onChange={(s) => setText({ scope: s })} />
        <Switch<Match> label="Match" value={match} options={[['contains', 'Contains'], ['equals', 'Whole value']]} onChange={(m) => setText({ match: m })} />
      </div>
      {refused ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300" data-testid="text-refused">
          The plugin refused the free text: {refused}
        </span>
      ) : null}
      <p id="query-text-says" className="text-xs text-muted" data-testid="text-says">
        {describeText(value.trim(), scope, match)}
      </p>
    </div>
  );
}
