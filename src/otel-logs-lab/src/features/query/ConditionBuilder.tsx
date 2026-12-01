// The conditions of the query bar (design 3.2): the chips, and one input that builds a condition from a
// field name, an operator and values. Everything works from the keyboard: arrows move, Enter picks,
// Escape cancels, Backspace in an empty input steps back (and from an empty draft edits the last chip).

import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { suggestSpec, type SuggestAcc } from '../../api/parts';
import { useParts, type PartsView } from '../../api/useParts';
import type { Condition, SuggestRequest, Window } from '../../api/wire';
import { Chip } from '../../components/Chip';
import { FieldMark } from '../../components/FieldMark';
import { shortName } from '../../lib/fieldpath';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { encodeCondition } from '../../state/address';
import {
  chooseField,
  chooseOp,
  conditionOf,
  editDraft,
  EMPTY_DRAFT,
  fieldOptions,
  isPickable,
  isSetOp,
  kindsOf,
  OP_WORDS,
  opOptions,
  placeCondition,
  stepBack,
  suggestsFor,
  toggleValue,
  valueOptions,
  type Draft,
  type Option,
} from './builder';
import { onOpenConditionBuilder, SERVICE_KEY } from '../../state/actions';
import { useFieldNames, type FieldNamesView } from '../../state/fieldnames';
import type { Marks } from '../../state/outcome';
import { useCountedValues } from '../../state/stats';

export const SUGGEST_DEBOUNCE_MS = 150;
const SUGGEST_LIMIT = 50;

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setV(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return v;
}

const PLACEHOLDER: Record<Draft['stage'], string> = {
  field: 'Add a condition: type a field name',
  op: 'Choose an operator',
  value: 'Type or choose a value',
};

export function ConditionBuilder({
  where,
  setWhere,
  window: w,
  zone,
  marks,
}: {
  where: Condition[];
  setWhere: (w: Condition[]) => void;
  window: Window;
  zone: Zone;
  marks: Marks;
}) {
  // The draft, the condition it edits and the highlight are also kept in refs, so that keys typed faster
  // than React renders (a test tool, a quick typist) act on the latest state, never on a closure's.
  const [draft, setDraftState] = useState<Draft>(EMPTY_DRAFT);
  const draftRef = useRef<Draft>(EMPTY_DRAFT);
  const editingRef = useRef<Condition | null>(null);
  const [editing, setEditingState] = useState<Condition | null>(null);
  // An option the user moved to with the arrows; `null` is the default: the first option while choosing a
  // field or an operator, and none for values, where Enter takes the typed text.
  const movedRef = useRef<number | null>(null);
  const [moved, setMoved] = useState<number | null>(null);
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();

  const setDraft = (d: Draft, keepMoved = false) => {
    draftRef.current = d;
    setDraftState(d);
    setError(null);
    if (!keepMoved) setMovedTo(null);
  };
  const setMovedTo = (i: number | null) => {
    movedRef.current = i;
    setMoved(i);
  };
  const setEditing = (c: Condition | null) => {
    editingRef.current = c;
    setEditingState(c);
  };

  // Asked on first use, then shared with the fields panel.
  const names = useFieldNames(open || draft.stage !== 'field');

  const valueKey = draft.stage === 'value' ? draft.key : null;
  // The fields panel's exact counts when that field is open there; they replace `suggest`.
  const counted = useCountedValues(valueKey);
  const suggestKey = draft.stage === 'value' && suggestsFor(draft.key, draft.op) && !counted ? draft.key : null;
  const term = useDebounced(draft.stage === 'value' ? draft.text : '', SUGGEST_DEBOUNCE_MS);
  const suggestRequest = useMemo<SuggestRequest | null>(
    () => (suggestKey !== null ? { op: 'suggest', after: w.after, before: w.before, key: suggestKey, term, limit: SUGGEST_LIMIT } : null),
    [suggestKey, term, w.after, w.before],
  );
  // A new term is a new question: the hook drops answers to an older one.
  const suggestions = useParts(suggestSpec, suggestRequest);

  const optionsOf = (d: Draft): Option[] => {
    if (d.stage === 'field') return fieldOptions(names, d.text);
    if (d.stage === 'op') return opOptions(d.key, kindsOf(d.key, names.names), d.text);
    return valueOptions(d, suggestions.data?.values ?? [], counted);
  };
  const options = optionsOf(draft);
  const pickableOf = (opts: Option[]) => opts.map((o, i) => (isPickable(o) ? i : -1)).filter((i) => i >= 0);
  const activeOf = (d: Draft, opts: Option[], m: number | null): number | null => {
    const pickable = pickableOf(opts);
    if (m !== null && pickable.includes(m)) return m;
    return d.stage !== 'value' && pickable.length > 0 ? pickable[0]! : null;
  };
  const activeIndex = activeOf(draft, options, moved);

  const reset = () => {
    setDraft(EMPTY_DRAFT);
    setEditing(null);
  };

  const commit = (d: Extract<Draft, { stage: 'value' }>, extra?: string | null) => {
    const r = conditionOf(d, extra);
    if ('error' in r) return setError(r.error);
    setWhere(placeCondition(where, r.condition, editingRef.current));
    reset();
  };

  const pick = (o: Option) => {
    const d = draftRef.current;
    if (o.kind === 'field') return setDraft(chooseField(o.path));
    if (o.kind === 'op' && d.stage === 'op') {
      const { draft: next, editing: e } = chooseOp(d.key, o.op, where);
      if (e) setEditing(e);
      setDraft(next);
      // The value is typed next: the input has the focus whether the operator was chosen by key or by click.
      input.current?.focus();
      return;
    }
    if (o.kind === 'value' && d.stage === 'value') {
      if (!isSetOp(d.op)) return commit(d, o.value);
      setDraft(toggleValue(d, o.value));
    }
  };

  const edit = (c: Condition) => {
    setEditing(c);
    setDraft(editDraft(c));
    setOpen(true);
    input.current?.focus();
  };

  // The fields panel's "add a condition" opens the builder at that field's operators.
  useEffect(
    () =>
      onOpenConditionBuilder((key) => {
        setEditing(null);
        setDraft(chooseField(key));
        setOpen(true);
        input.current?.focus();
      }),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- subscribes once; the handler only writes refs and state
    [],
  );

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    const d = draftRef.current;
    const opts = optionsOf(d);
    const current = activeOf(d, opts, movedRef.current);
    const move = (delta: number) => {
      const pickable = pickableOf(opts);
      if (pickable.length === 0) return;
      const at = current === null ? -1 : pickable.indexOf(current);
      const next = at < 0 ? (delta > 0 ? 0 : pickable.length - 1) : (at + delta + pickable.length) % pickable.length;
      setMovedTo(pickable[next]!);
      setOpen(true);
    };
    switch (e.key) {
      case 'ArrowDown':
        e.preventDefault();
        return move(1);
      case 'ArrowUp':
        e.preventDefault();
        return move(-1);
      case 'Enter': {
        e.preventDefault();
        // For values, Enter takes the typed text unless the user moved to an option with the arrows.
        if (d.stage === 'value' && movedRef.current === null) return commit(d);
        const o = current !== null ? opts[current] : undefined;
        if (o) return pick(o);
        return;
      }
      case 'Escape':
        if (d !== EMPTY_DRAFT || open) {
          e.preventDefault();
          reset();
          setOpen(false);
        }
        return;
      case 'Backspace': {
        if (d.text !== '') return;
        e.preventDefault();
        const back = stepBack(d);
        if (back) return setDraft(back);
        const last = where[where.length - 1];
        if (last) edit(last);
        return;
      }
    }
  };

  const setText = (text: string) => {
    setDraft({ ...draftRef.current, text } as Draft);
    setOpen(true);
  };

  const optionId = (i: number) => `${listId}-o${i}`;
  const editingCode = editing ? encodeCondition(editing) : null;

  return (
    <div className="relative flex min-w-0 flex-1 flex-wrap items-center gap-1" data-testid="condition-builder">
      {where.map((c) => {
        const code = encodeCondition(c);
        if (code === editingCode) return null;
        return (
          <Chip
            key={code}
            condition={c}
            searched={marks.searched.has(c.key)}
            error={marks.refused.get(code)}
            onEdit={() => edit(c)}
            onRemove={() => setWhere(where.filter((x) => x !== c))}
          />
        );
      })}

      {draft.stage !== 'field' ? (
        <span className="inline-flex flex-wrap items-center gap-1 rounded border border-dashed border-accent px-1 py-0.5 text-sm" data-testid="draft">
          <FieldMark path={draft.key} />
          <span className="font-medium" title={draft.key}>
            {shortName(draft.key)}
          </span>
          {draft.stage === 'value' ? <span className="text-muted">{OP_WORDS[draft.op]}</span> : null}
          {draft.stage === 'value'
            ? draft.values.map((v, i) => (
                <span key={i} className="inline-flex items-center rounded bg-panel px-1">
                  <span className={v === null ? 'italic text-muted' : ''}>{v === null ? 'no value' : v}</span>
                  <button
                    type="button"
                    className="px-0.5 text-muted"
                    aria-label={`Take out ${v === null ? 'no value' : v}`}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => setDraft(toggleValue(draftRef.current as Extract<Draft, { stage: 'value' }>, v))}
                  >
                    ×
                  </button>
                </span>
              ))
            : null}
        </span>
      ) : null}

      <input
        ref={input}
        role="combobox"
        aria-label="Add a condition"
        aria-expanded={open && options.length > 0}
        aria-controls={listId}
        aria-autocomplete="list"
        aria-activedescendant={open && activeIndex !== null ? optionId(activeIndex) : undefined}
        data-testid="builder-input"
        className="min-w-40 flex-1 rounded border border-line bg-panel px-2 py-0.5"
        placeholder={PLACEHOLDER[draft.stage]}
        value={draft.text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKeyDown}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
      />
      {draft.stage === 'value' ? (
        <button type="button" className="rounded border border-line px-2 py-0.5" onMouseDown={(e) => e.preventDefault()} onClick={() => commit(draft)}>
          {editing ? 'Apply' : 'Add'}
        </button>
      ) : null}
      {error ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300">
          {error}
        </span>
      ) : null}

      {open ? (
        <div className="absolute left-0 top-full z-40 mt-1 max-h-80 w-[min(92vw,30rem)] overflow-auto rounded-md border border-line bg-panel p-1 shadow-lg">
          <ul id={listId} role="listbox" aria-label={PLACEHOLDER[draft.stage]} data-testid="builder-options">
            {options.map((o, i) =>
              o.kind === 'heading' ? (
                <li key={i} role="presentation" className="px-2 pt-1.5 text-xs font-semibold text-muted">
                  {o.label}
                </li>
              ) : (
                <li
                  key={i}
                  id={optionId(i)}
                  role="option"
                  aria-selected={i === activeIndex}
                  data-active={i === activeIndex}
                  className={`flex cursor-default items-center gap-1.5 rounded px-2 py-0.5 ${i === activeIndex ? 'bg-accent text-accent-fg' : ''}`}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => pick(o)}
                  title={o.kind === 'field' ? o.path : undefined}
                >
                  <OptionContent option={o} services={names.services} />
                </li>
              ),
            )}
          </ul>
          <BuilderNote draft={draft} names={names} suggestions={suggestions} zone={zone} empty={options.length === 0} counted={counted !== null} />
        </div>
      ) : null}
    </div>
  );
}

/** Where a field is found, in words; for the service name, how many services send none (2.6). */
export function servicesWords(key: string, services: number, total: number): string {
  if (key === SERVICE_KEY) {
    const without = total - services;
    return without > 0 ? `${services} named; ${without} without a name` : `all ${total} services`;
  }
  return services === total ? `in all ${total} services` : `in ${services} of ${total} services`;
}

function OptionContent({ option: o, services }: { option: Option; services: number }) {
  if (o.kind === 'field')
    return (
      <>
        <FieldMark path={o.path} />
        <span className="truncate">{shortName(o.path)}</span>
        <span className="ml-auto shrink-0 text-xs opacity-75">{o.info ? servicesWords(o.path, o.info.services, services) : 'use this path'}</span>
      </>
    );
  if (o.kind === 'op') return <span>{OP_WORDS[o.op]}</span>;
  if (o.kind === 'value')
    return (
      <>
        <span aria-hidden className="w-3">
          {o.selected ? '✓' : ''}
        </span>
        <span className={o.value === null ? 'italic' : 'truncate'}>{o.value === null ? 'no value' : o.typed ? `“${o.value}”` : o.value}</span>
        {o.count !== undefined ? <span className="ml-auto shrink-0 text-xs tabular-nums opacity-75">{o.count.toLocaleString('en-US')}</span> : null}
        {o.selected ? <span className="sr-only">(chosen)</span> : null}
      </>
    );
  return null;
}

function BuilderNote({
  draft,
  names,
  suggestions,
  zone,
  empty,
  counted,
}: {
  draft: Draft;
  names: FieldNamesView;
  suggestions: PartsView<SuggestAcc>;
  zone: Zone;
  empty: boolean;
  counted: boolean;
}) {
  const lines: string[] = [];
  if (draft.stage === 'field') {
    const s = names.state;
    if (s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && names.names.length === 0)) lines.push('Reading the field names of the range…');
    else if (s.kind === 'failed') lines.push(`Field names could not be read: ${s.message}`);
    else if (empty) lines.push('No field of the range has this name. Type a full path (attributes.…) to use it anyway.');
    if (names.truncated || names.issues.some((i) => i.kind === 'budget')) lines.push('The list of names may be incomplete.');
  }
  if (draft.stage === 'value' && counted) lines.push('Values with their counts, from the fields panel, where this field is open.');
  else if (draft.stage === 'value' && suggestsFor(draft.key, draft.op)) {
    const s = suggestions.state;
    if (s.kind === 'loading' || s.kind === 'busy') lines.push('Looking for values…');
    else if (s.kind === 'failed') lines.push(`Values could not be read: ${s.message}`);
    else if (suggestions.covered && suggestions.hasMore)
      lines.push(`Values seen from ${formatSeconds(suggestions.covered.after, zone)} ${zoneLabel(zone, suggestions.covered.after * 1000)} on.`);
  }
  if (draft.stage === 'value' && isSetOp(draft.op)) lines.push('Enter adds the condition with what is typed. To choose values, move with the arrows and press Enter.');
  if (lines.length === 0) return null;
  return (
    <div className="border-t border-line px-2 pt-1 text-xs text-muted" data-testid="builder-note">
      {lines.map((l, i) => (
        <p key={i}>{l}</p>
      ))}
    </div>
  );
}
