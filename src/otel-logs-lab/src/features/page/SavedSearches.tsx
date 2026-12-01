// The saved searches' popover in the bar (design 3.7): save the current address under a name, with or
// without its range; list, open, rename and delete, all from the keyboard.

import { useId, useState, useSyncExternalStore, type KeyboardEvent } from 'react';
import { Popover, PopoverContent, PopoverTrigger } from '../../components/ui/Popover';
import { formatSpan, type Range } from '../../state/address';
import { useAddressState } from '../../state/store';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { announce } from './announce';
import { openAddress } from './applyAddress';
import { addressToOpen, problemWords, savedSearches, searchToSave, suggestName, type SavedSearch } from './saved';

const btn = 'rounded border border-line px-1.5 py-0.5';

export function rangeWords(r: Range, zone: Zone): string {
  if (r.kind === 'relative') return `the last ${formatSpan(r.seconds)}`;
  return `${formatSeconds(r.after, zone)} to ${formatSeconds(r.before, zone)} ${zoneLabel(zone, r.after * 1000)}`;
}

function useSaved() {
  const s = savedSearches();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}

export function SavedSearchesButton({ open, onOpenChange }: { open: boolean; onOpenChange: (o: boolean) => void }) {
  const { items } = useSaved();
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger className={btn} data-testid="saved-trigger">
        Saved{items.length > 0 ? ` (${items.length})` : ''}
      </PopoverTrigger>
      {open ? (
        <PopoverContent label="Saved searches">
          <SavedPanel onDone={() => onOpenChange(false)} />
        </PopoverContent>
      ) : null}
    </Popover>
  );
}

export function SavedPanel({ onDone }: { onDone: () => void }) {
  const { address } = useAddressState();
  const { items, problem } = useSaved();
  const store = savedSearches();
  const [name, setName] = useState(() => suggestName(address));
  const [withRange, setWithRange] = useState(false);
  const [renaming, setRenaming] = useState<{ id: string; text: string; error: string | null } | null>(null);
  const [notice, setNotice] = useState<{ text: string; undo?: SavedSearch } | null>(null);
  const [opened, setOpened] = useState<string[] | null>(null);
  const rangeId = useId();
  const replaces = store.find(name);

  const save = () => {
    const entry = store.save(name, searchToSave(address, withRange), withRange);
    if (!entry) return setNotice({ text: 'Give the search a name.' });
    setNotice({ text: `Saved “${entry.name}”${withRange ? ' with its range' : ''}.` });
  };

  const open = (s: SavedSearch) => {
    const { address: next, problems } = addressToOpen(s, address);
    openAddress(next);
    if (problems.length > 0) {
      setOpened(problems);
      return;
    }
    announce(`Opened the saved search “${s.name}”.`);
    onDone();
  };

  const remove = (s: SavedSearch) => {
    store.remove(s.id);
    setNotice({ text: `Deleted “${s.name}”.`, undo: s });
  };

  const commitRename = () => {
    if (!renaming) return;
    if (store.rename(renaming.id, renaming.text)) setRenaming(null);
    else setRenaming({ ...renaming, error: renaming.text.trim() === '' ? 'A name is needed.' : 'Another saved search has that name.' });
  };

  // Up and Down move between the saved searches; F2 renames and Delete deletes the one with the focus.
  const onItemKey = (e: KeyboardEvent<HTMLButtonElement>, s: SavedSearch) => {
    const list = (e.currentTarget.closest('ul') as HTMLElement | null)?.querySelectorAll<HTMLButtonElement>('[data-saved-open]');
    const all = list ? [...list] : [];
    const i = all.indexOf(e.currentTarget);
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      all[Math.min(all.length - 1, Math.max(0, i + (e.key === 'ArrowDown' ? 1 : -1)))]?.focus();
    } else if (e.key === 'F2') {
      e.preventDefault();
      setRenaming({ id: s.id, text: s.name, error: null });
    } else if (e.key === 'Delete') {
      e.preventDefault();
      (all[i + 1] ?? all[i - 1])?.focus();
      remove(s);
    }
  };

  return (
    <div className="flex w-[min(90vw,26rem)] flex-col gap-2" data-testid="saved-panel">
      <div className="text-sm font-semibold">Saved searches</div>
      {problem ? (
        <p role="status" className="text-xs text-amber-800 dark:text-amber-300" data-testid="saved-problem">
          {problemWords(problem)}
        </p>
      ) : null}

      <form
        className="flex flex-col gap-1 border-b border-line pb-2"
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
      >
        <label className="flex flex-col gap-0.5 text-xs">
          Name of the current search
          <input
            autoFocus
            className="rounded border border-line bg-panel px-1 py-0.5 text-sm"
            value={name}
            maxLength={100}
            onChange={(e) => setName(e.target.value)}
            data-testid="saved-name"
          />
        </label>
        <label className="flex items-center gap-1 text-xs">
          <input type="checkbox" checked={withRange} onChange={(e) => setWithRange(e.target.checked)} aria-describedby={rangeId} data-testid="saved-with-range" />
          Keep the range
          <span id={rangeId} className="text-muted">
            ({rangeWords(address.range, address.zone)}); without it, opening keeps the page's range
          </span>
        </label>
        <div className="flex items-center gap-2">
          <button type="submit" className={btn}>
            {replaces ? 'Replace' : 'Save'}
          </button>
          {replaces ? <span className="text-xs text-muted">Replaces the saved search “{replaces.name}”.</span> : null}
        </div>
      </form>

      {notice ? (
        <p role="status" className="flex items-center gap-2 text-xs" data-testid="saved-notice">
          {notice.text}
          {notice.undo ? (
            <button
              type="button"
              className={btn}
              onClick={() => {
                const u = notice.undo!;
                store.save(u.name, u.search, u.withRange);
                setNotice({ text: `Restored “${u.name}”.` });
              }}
            >
              Undo
            </button>
          ) : null}
        </p>
      ) : null}
      {opened ? (
        <p role="alert" className="text-xs text-amber-800 dark:text-amber-300" data-testid="saved-opened-problems">
          Opened, but parts of it could not be read and were left at their defaults: {opened.join('; ')}
        </p>
      ) : null}

      {items.length === 0 ? (
        <p className="text-xs text-muted">Nothing saved yet. Saved searches stay in this browser only.</p>
      ) : (
        <ul className="flex max-h-72 flex-col gap-1 overflow-auto" aria-label="Saved searches" data-testid="saved-list">
          {items.map((s) => (
            <li key={s.id} className="flex items-center gap-1">
              {renaming?.id === s.id ? (
                <span className="flex flex-1 flex-col">
                  <input
                    autoFocus
                    aria-label={`New name for “${s.name}”`}
                    aria-invalid={renaming.error !== null}
                    className="rounded border border-line bg-panel px-1 py-0.5"
                    value={renaming.text}
                    maxLength={100}
                    onChange={(e) => setRenaming({ ...renaming, text: e.target.value, error: null })}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        commitRename();
                      } else if (e.key === 'Escape') {
                        // Ends the renaming only; the popover stays open.
                        e.preventDefault();
                        e.stopPropagation();
                        setRenaming(null);
                      }
                    }}
                  />
                  {renaming.error ? (
                    <span role="alert" className="text-xs text-red-700 dark:text-red-300">
                      {renaming.error}
                    </span>
                  ) : null}
                </span>
              ) : (
                <button
                  type="button"
                  data-saved-open=""
                  className="flex min-w-0 flex-1 items-baseline gap-2 rounded px-1 py-0.5 text-left hover:bg-line/40 focus:bg-line/40"
                  onClick={() => open(s)}
                  onKeyDown={(e) => onItemKey(e, s)}
                  title={s.search}
                >
                  <span className="truncate">{s.name}</span>
                  <span className="shrink-0 text-xs text-muted">{s.withRange ? 'with its range' : 'any range'}</span>
                </button>
              )}
              {renaming?.id === s.id ? (
                <button type="button" className={btn} onClick={commitRename}>
                  Done
                </button>
              ) : (
                <button type="button" className={btn} aria-label={`Rename “${s.name}”`} onClick={() => setRenaming({ id: s.id, text: s.name, error: null })}>
                  Rename
                </button>
              )}
              <button type="button" className={btn} aria-label={`Delete “${s.name}”`} onClick={() => remove(s)}>
                Delete
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
