// The conditions of the query bar (design 3.2): the chips, and one input that builds a condition from a
// field name, an operator and values. Everything works from the keyboard: arrows move, Enter picks,
// Escape closes the list, then drops the draft, then goes to the list; Backspace in an empty input steps back (and from an empty draft edits the last chip).
// The chips take at most two rows and then scroll inside their box, so that many conditions never push the
// page down; the completion list is drawn above the page, under the input.

import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject } from 'react';
import { createPortal } from 'react-dom';
import { leaveBoxForList } from '../page/useKeyboard';
import { hasNoCompletion, useSuggest, type SuggestView } from '../../api/suggest';
import { CONDITIONS_MAX, type Condition, type SuggestRequest, type Window } from '../../api/wire';
import { Chip } from '../../components/Chip';
import { FieldMark } from '../../components/FieldMark';
import { Truncate } from '../../components/Truncate';
import { shortName } from '../../lib/fieldpath';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { encodeCondition } from '../../state/address';
import {
  chooseField,
  chooseOp,
  clashWords,
  conditionOf,
  countedOf,
  countedOverflow,
  editDraft,
  EMPTY_DRAFT,
  fieldOptions,
  isPickable,
  isSetOp,
  comparisonNote,
  kindsOf,
  missingWords,
  OP_WORDS,
  opOptions,
  stepBack,
  suggestsFor,
  toggleValue,
  valueOptions,
  type Draft,
  type Option,
} from './builder';
import { onOpenConditionBuilder, SERVICE_KEY } from '../../state/actions';
import { searchNames, useFieldNameSearch, useFieldNames, type FieldNameSearch, type FieldNamesView } from '../../state/fieldnames';
import { useShortcuts, type Shortcut } from '../../state/keys';
import type { Marks } from '../../state/outcome';
import { placeCondition } from '../../state/query';
import { scrollIntoRegion } from '../../lib/scroll';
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

const QUERY_KEYS: readonly Shortcut[] = [
  { keys: ['ArrowUp', 'ArrowDown'], label: 'Move between the offered names, operators and values', scope: 'query' },
  { keys: ['Enter'], label: 'Take the offered item; add the value', scope: 'query' },
  { keys: ['Backspace'], label: 'In an empty box: step back, or edit the last condition', scope: 'query' },
  { keys: ['Escape'], label: 'Close the list of choices; again: drop the condition being written; again: go to the list', scope: 'query' },
];

const PLACEHOLDER: Record<Draft['stage'], string> = {
  field: 'Add a condition: type a field name',
  op: 'Choose an operator',
  value: 'Type or choose a value',
};

/** The plugin takes at most 64 conditions (R10): the builder stops there. */
const FULL_WORDS = `The query holds ${CONDITIONS_MAX} conditions, the most the agent takes: remove one to add another.`;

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
  // An option the user moved to with the arrows; `null` is the default: the first operator while choosing
  // one, the first option once something is typed for a field or a value, and none at the start of a new
  // condition (the field step, nothing typed), so a second Enter after a condition was added does nothing.
  const movedRef = useRef<number | null>(null);
  const [moved, setMoved] = useState<number | null>(null);
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Says that a clash opened the existing condition for editing; it stays until the draft is done.
  const [notice, setNotice] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const listId = useId();

  useShortcuts(QUERY_KEYS);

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
  // The fields panel's exact counts when that field is open there. They replace `suggest` only when they
  // hold every value; otherwise the suggestions complete them in the same list.
  const countedValues = useCountedValues(valueKey);
  const counted = useMemo(() => (countedValues ? countedOf(countedValues) : null), [countedValues]);
  const suggestKey = draft.stage === 'value' && suggestsFor(draft.key, draft.op) && (!counted || counted.partial) ? draft.key : null;
  const term = useDebounced(draft.stage === 'value' ? draft.text : '', SUGGEST_DEBOUNCE_MS);
  const suggestRequest = useMemo<SuggestRequest | null>(
    () => (suggestKey !== null ? { op: 'suggest', after: w.after, before: w.before, key: suggestKey, term, limit: SUGGEST_LIMIT } : null),
    [suggestKey, term, w.after, w.before],
  );
  // A new term is a new question: the hook drops answers to an older one.
  const suggestions = useSuggest(suggestRequest);

  // When the shared answer does not hold every name, a typed name is also asked of the plugin, which
  // matches it against every name of the files of the range.
  const nameTerm = useDebounced(draft.stage === 'field' ? draft.text.trim() : '', SUGGEST_DEBOUNCE_MS);
  const nameSearch = useFieldNameSearch(nameTerm, names.truncated);
  const allNames = useMemo(() => {
    if (nameSearch.fields.length === 0) return names;
    return {
      names: names.names,
      search: (t: string, limit?: number) => {
        const local = names.search(t, limit);
        const seen = new Set(local.map((n) => n.key));
        const extra = nameSearch.fields.filter((f) => !seen.has(f.key));
        return extra.length === 0 ? local : searchNames([...local, ...extra], t, limit);
      },
    };
  }, [names, nameSearch.fields]);

  const optionsOf = (d: Draft): Option[] => {
    if (d.stage === 'field') return fieldOptions(allNames, d.text);
    if (d.stage === 'op') return opOptions(d.key, kindsOf(d.key, names.names), d.text);
    return valueOptions(d, suggestRequest ? suggestions.values : [], counted);
  };
  const options = optionsOf(draft);
  const pickableOf = (opts: Option[]) => opts.map((o, i) => (isPickable(o) ? i : -1)).filter((i) => i >= 0);
  const activeOf = (d: Draft, opts: Option[], m: number | null): number | null => {
    const pickable = pickableOf(opts);
    if (m !== null && pickable.includes(m)) return m;
    if (pickable.length === 0) return null;
    return d.stage === 'op' || d.text !== '' ? pickable[0]! : null;
  };
  const activeIndex = activeOf(draft, options, moved);

  const reset = () => {
    setDraft(EMPTY_DRAFT);
    setEditing(null);
    setNotice(null);
  };

  const editClash = (existing: Condition, draftOf: Draft) => {
    setEditing(existing);
    setDraft(draftOf);
    setNotice(clashWords(existing.key));
  };

  const commit = (d: Extract<Draft, { stage: 'value' }>, extra?: string | null) => {
    const r = conditionOf(d, extra);
    if ('error' in r) return setError(r.error);
    const p = placeCondition(where, r.condition, editingRef.current);
    if (p.kind === 'clash') return editClash(p.existing, editDraft(p.edited));
    if (p.where.length > CONDITIONS_MAX) return setError(FULL_WORDS);
    setWhere(p.where);
    reset();
  };

  const pick = (o: Option) => {
    const d = draftRef.current;
    if (o.kind === 'field') return setDraft(chooseField(o.path));
    if (o.kind === 'op' && d.stage === 'op') {
      const r = chooseOp(d.key, o.op, where, editingRef.current);
      if (r.clash && r.editing) editClash(r.editing, r.draft);
      else {
        setEditing(r.editing);
        setDraft(r.draft);
      }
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
    setNotice(null);
    setOpen(true);
    input.current?.focus();
  };

  // The fields panel's "add a condition" opens the builder at that field's operators.
  useEffect(
    () =>
      onOpenConditionBuilder((key) => {
        setEditing(null);
        setNotice(null);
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
        const o = current !== null ? opts[current] : undefined;
        // For values, Enter adds the condition: with the highlighted value (the typed text or the first
        // suggestion), or with what is chosen when nothing is typed. An option the user moved to with the
        // arrows is picked as a click picks it (a set's value is chosen, and the condition waits for more).
        if (d.stage === 'value' && movedRef.current === null) return commit(d, o && o.kind === 'value' ? o.value : undefined);
        if (o) return pick(o);
        return;
      }
      case 'Escape':
        // The first Escape closes the list; with the list closed, it drops the draft.
        if (open) {
          e.preventDefault();
          setOpen(false);
        } else if (d !== EMPTY_DRAFT) {
          e.preventDefault();
          reset();
        } else {
          // Nothing left to close or drop: single keys type here, so the page's keys need the focus elsewhere.
          e.preventDefault();
          leaveBoxForList();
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

  // A chip added (or changed in place) is scrolled into the chips' box; the input follows the chips.
  const codes = where.map(encodeCondition).join('\n');
  const shownCodes = useRef(codes);
  useLayoutEffect(() => {
    const before = new Set(shownCodes.current.split('\n'));
    shownCodes.current = codes;
    const added = where.map(encodeCondition).find((c) => !before.has(c));
    if (added === undefined || !box.current) return;
    for (const chip of box.current.querySelectorAll<HTMLElement>('[data-chip]')) if (chip.dataset.chip === added) scrollIntoRegion(chip);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `codes` stands for `where`
  }, [codes]);
  // While a draft is built, the input stays in view in the chips' box.
  useLayoutEffect(() => {
    if (open && input.current) scrollIntoRegion(input.current);
  }, [open, draft]);

  const place = useListPlace(open, input, box, [draft, where, error, notice]);

  return (
    <div className="flex min-w-0 flex-1 flex-col gap-0.5">
      <div
        ref={box}
        className="flex max-h-[3.75rem] min-w-0 flex-1 flex-wrap items-center gap-1 overflow-y-auto"
        data-testid="condition-builder"
      >
        {where.map((c) => {
          const code = encodeCondition(c);
          if (code === editingCode) return null;
          return (
            <Chip
              key={code}
              condition={c}
              searched={marks.searched.has(c.key)}
              error={marks.refusals.get(code)}
              onEdit={() => edit(c)}
              onRemove={() => {
                setWhere(where.filter((x) => x !== c));
                // The × goes with its chip; the focus would fall to the document.
                input.current?.focus();
              }}
            />
          );
        })}

        {draft.stage !== 'field' ? (
          <span className="inline-flex flex-wrap items-center gap-1 rounded border border-dashed border-accent px-1 py-0.5 text-sm" data-testid="draft">
            <FieldMark path={draft.key} />
            <span className="min-w-0 max-w-[16rem]" title={draft.key}>
              <Truncate text={shortName(draft.key)} from="start" inControl tip={false} className="font-medium" />
            </span>
            {draft.stage === 'value' ? <span className="text-muted">{OP_WORDS[draft.op]}</span> : null}
            {draft.stage === 'value'
              ? draft.values.map((v, i) => (
                  <span key={i} className="inline-flex min-w-0 max-w-[16rem] items-center rounded bg-panel px-1">
                    {v === null ? <span className="italic text-muted">no value</span> : <Truncate text={v} />}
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
            <button
              type="button"
              className="px-0.5 text-muted hover:text-fg"
              aria-label="Drop this condition"
              title="Drop this condition"
              data-testid="draft-drop"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                reset();
                input.current?.focus();
              }}
            >
              ×
            </button>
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
      </div>
      {error ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300">
          {error}
        </span>
      ) : null}
      {/* Said at the top of the list, over the page, so that it moves nothing; and to screen readers. */}
      <span role="status" className="sr-only">
        {notice}
      </span>

      {open && place
        ? createPortal(
            <div
              className="fixed z-50 overflow-auto rounded-md border border-line bg-panel p-1 shadow-lg"
              style={{ left: place.left, top: place.top, width: place.width, maxHeight: place.maxHeight }}
              data-testid="builder-popup"
              // The input keeps the focus (and the list stays open) whatever is pressed in the list.
              onMouseDown={(e) => e.preventDefault()}
            >
              {notice ? (
                <p className="border-b border-line px-2 pb-1 text-xs text-muted" data-testid="builder-notice">
                  {notice}
                </p>
              ) : null}
              <ul id={listId} role="listbox" aria-label={PLACEHOLDER[draft.stage]} data-testid="builder-options">
                {groupsOf(options).map((g) => {
                  const items = g.items.map(([i, o]) => (
                    <li
                      key={i}
                      id={optionId(i)}
                      role="option"
                      aria-selected={i === activeIndex}
                      data-active={i === activeIndex}
                      className={`flex cursor-default items-center gap-1.5 rounded px-2 py-0.5 ${i === activeIndex ? 'bg-accent text-accent-fg' : ''}`}
                      onClick={() => pick(o)}
                      title={o.kind === 'field' ? o.path : undefined}
                    >
                      <OptionContent option={o} services={names.services} />
                    </li>
                  ));
                  if (g.heading === null) return items;
                  // A group with its heading as its name, so that screen readers say the level once.
                  const headingId = `${listId}-g${g.at}`;
                  return (
                    <li key={`g${g.at}`} role="presentation">
                      <div id={headingId} className="px-2 pt-1.5 text-xs font-semibold text-muted">
                        {g.heading}
                      </div>
                      <ul role="group" aria-labelledby={headingId}>
                        {items}
                      </ul>
                    </li>
                  );
                })}
              </ul>
              <BuilderNote
                draft={draft}
                names={names}
                nameSearch={draft.stage === 'field' && nameTerm === draft.text.trim() ? nameSearch : null}
                suggestions={suggestions}
                zone={zone}
                empty={options.length === 0}
                counted={counted !== null}
                countedMore={counted !== null && draft.stage === 'value' && countedOverflow(counted, draft.text)}
                full={where.length >= CONDITIONS_MAX && editing === null}
              />
            </div>,
            document.body,
          )
        : null}
    </div>
  );
}

/** The options split at their headings; options before any heading form a group with none. */
function groupsOf(options: Option[]): { heading: string | null; at: number; items: [number, Option][] }[] {
  const out: { heading: string | null; at: number; items: [number, Option][] }[] = [];
  for (let i = 0; i < options.length; i++) {
    const o = options[i]!;
    if (o.kind === 'heading') out.push({ heading: o.label, at: i, items: [] });
    else {
      if (out.length === 0) out.push({ heading: null, at: -1, items: [] });
      out[out.length - 1]!.items.push([i, o]);
    }
  }
  return out;
}

const POPUP_WIDTH = 480;
const POPUP_MAX_HEIGHT = 320;
const EDGE = 8;

interface ListPlace {
  left: number;
  top: number;
  width: number;
  maxHeight: number;
}

/**
 * Where the completion list sits on the page: under the input (kept inside the chips' box when the input is
 * scrolled out of it), inside the window at any width. Follows scrolling and resizing while open.
 */
function useListPlace(open: boolean, input: RefObject<HTMLInputElement | null>, box: RefObject<HTMLDivElement | null>, deps: unknown[]): ListPlace | null {
  const [place, setPlace] = useState<ListPlace | null>(null);
  useLayoutEffect(() => {
    if (!open) return;
    const measure = () => {
      const el = input.current;
      if (!el) return;
      const r = el.getBoundingClientRect();
      const b = box.current?.getBoundingClientRect() ?? r;
      const vw = document.documentElement.clientWidth || window.innerWidth;
      const vh = window.innerHeight;
      const width = Math.max(0, Math.min(POPUP_WIDTH, vw - 2 * EDGE));
      const left = Math.max(EDGE, Math.min(r.left, vw - width - EDGE));
      const top = Math.min(Math.max(r.bottom, b.top), b.bottom) + 4;
      const maxHeight = Math.max(120, Math.min(POPUP_MAX_HEIGHT, vh - top - EDGE));
      setPlace((p) => (p && p.left === left && p.top === top && p.width === width && p.maxHeight === maxHeight ? p : { left, top, width, maxHeight }));
    };
    measure();
    window.addEventListener('resize', measure);
    window.addEventListener('scroll', measure, true);
    return () => {
      window.removeEventListener('resize', measure);
      window.removeEventListener('scroll', measure, true);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `deps` are what moves the input
  }, [open, input, box, ...deps]);
  return open ? place : null;
}

/** Where a field is found, in words; for the service name, how many services send none (2.6). */
export function servicesWords(key: string, services: number, total: number): string {
  if (key === SERVICE_KEY) {
    const without = total - services;
    if (without > 0) return `${services} named; ${without} without a name`;
    return total === 1 ? 'the only service' : `all ${total} services`;
  }
  if (services !== total) return `in ${services} of ${total} services`;
  return total === 1 ? 'in the only service' : `in all ${total} services`;
}

function OptionContent({ option: o, services }: { option: Option; services: number }) {
  if (o.kind === 'field')
    return (
      <>
        {/* The group's name says the level. */}
        <FieldMark path={o.path} silent />
        <Truncate text={shortName(o.path)} from="start" inControl className="flex-1" />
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
        {o.value === null ? (
          <span className="italic">no value</span>
        ) : (
          <Truncate text={o.cut ? `${o.value}…` : o.value} className="flex-1">
            {o.typed ? `“${o.value}”` : o.cut ? `${o.value}…` : o.value}
          </Truncate>
        )}
        {o.cut ? <span className="ml-auto shrink-0 text-xs opacity-75">start of longer values: as text</span> : null}
        {o.count !== undefined ? <span className="ml-auto shrink-0 text-xs tabular-nums opacity-75">{o.count.toLocaleString('en-US')}</span> : null}
        {o.selected ? <span className="sr-only">(chosen)</span> : null}
      </>
    );
  return null;
}

function BuilderNote({
  draft,
  names,
  nameSearch,
  suggestions,
  zone,
  empty,
  counted,
  countedMore,
  full,
}: {
  draft: Draft;
  names: FieldNamesView;
  /** The plugin's search of every name for the typed text, once asked for it; `null` otherwise. */
  nameSearch: FieldNameSearch | null;
  suggestions: SuggestView;
  zone: Zone;
  empty: boolean;
  counted: boolean;
  /** More counted values match than are offered. */
  countedMore: boolean;
  /** The query holds as many conditions as the plugin takes, and no condition is being edited. */
  full: boolean;
}) {
  const lines: string[] = [];
  if (full) lines.push(FULL_WORDS);
  let action: { label: string; run: () => void } | null = null;
  if (draft.stage === 'field') {
    const s = names.state;
    if (s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && names.names.length === 0)) lines.push('Reading the field names of the range…');
    else if (s.kind === 'failed') lines.push(`Field names could not be read: ${s.message}`);
    else if (empty) lines.push('No field of the range has this name. Type a full path (attributes.…) to use it anyway.');
    if (names.truncated) {
      const k = nameSearch?.state.kind;
      if (!nameSearch || draft.text.trim() === '') lines.push('Not every name is listed: type part of a name to search them all.');
      else if (k === 'loading' || k === 'counting') lines.push('Searching every name…');
      else if (k === 'failed') lines.push('Only the listed names were searched.');
      else if (nameSearch.truncated) lines.push('Not every matching name is listed: type more of the name. A name longer than 1,024 bytes is never listed: type it whole.');
    }
  }
  const compared = draft.stage === 'value' ? comparisonNote(draft.key, draft.op) : null;
  if (compared) lines.push(compared);
  if (draft.stage === 'value' && hasNoCompletion(draft.key)) lines.push('Values of this field are not offered: paste or type the whole value.');
  else if (draft.stage === 'value' && suggestsFor(draft.key, draft.op)) {
    const asked = suggestions.key !== null;
    if (counted) lines.push(asked ? 'Values with a count are from the fields panel, where this field is open. Not every value could be counted, so values found by a search follow, without a count.' : 'Values with their counts, from the fields panel, where this field is open.');
    if (asked) {
      const s = suggestions.state;
      const from = suggestions.completeFrom !== null ? `${formatSeconds(suggestions.completeFrom, zone)} ${zoneLabel(zone, suggestions.completeFrom * 1000)}` : null;
      if (s.kind === 'failed' && !suggestions.searching) {
        lines.push(`Values could not be read: ${s.message}`);
        action = { label: 'Try again', run: suggestions.retry };
      } else if (suggestions.searching) lines.push(from ? `Still searching older files (complete from ${from}).` : 'Looking for values…');
      else if (suggestions.hasMore && from) {
        lines.push(`Searched the files from ${from} on.`);
        action = { label: 'Search older files', run: suggestions.continue };
      }
      if (isSetOp(draft.op) && suggestions.values.some((v) => v.cut)) lines.push('Some values are longer than can be shown; to find them, use “contains”.');
      const missing = missingWords(suggestions.issues);
      if (missing) lines.push(missing);
    }
    if ((asked && suggestions.full) || countedMore) lines.push('More values match: type more.');
  }
  if (draft.stage === 'value' && isSetOp(draft.op)) lines.push('Enter adds the condition with what is typed. To choose values, move with the arrows and press Enter.');
  if (lines.length === 0) return null;
  return (
    <div className="border-t border-line px-2 pt-1 text-xs text-muted" data-testid="builder-note">
      {lines.map((l, i) => (
        <p key={i}>{l}</p>
      ))}
      {action ? (
        <button type="button" className="mt-0.5 rounded border border-line px-1.5" onMouseDown={(e) => e.preventDefault()} onClick={action.run}>
          {action.label}
        </button>
      ) : null}
    </div>
  );
}
