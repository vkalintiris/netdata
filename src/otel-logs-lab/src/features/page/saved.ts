// Saved searches (design 3.7): named addresses kept in this browser, with or without their range. No export
// or import (review U18). The stored form carries a version; storage that is blocked, full or written by
// another version of the page never breaks the page: the list then lives for this visit only and says so.

import { decodeAddress, defaults, encodeAddress, PARAM_NAMES, PARAMS, type Address } from '../../state/address';

export const SAVED_KEY = 'otel-logs-lab.saved-searches';
export const SAVED_VERSION = 1;
export const NAME_MAX = 100;

export interface SavedSearch {
  id: string;
  name: string;
  /** The address as a query string, without the lab's switches. */
  search: string;
  /** Without its range, opening it keeps the page's range. */
  withRange: boolean;
  savedAt: number;
}

/** Why the list is not (or not only) in the browser's storage. */
export type StorageProblem = 'unavailable' | 'unreadable' | 'newer' | 'full';

export interface SavedState {
  items: readonly SavedSearch[];
  problem: StorageProblem | null;
}

export interface KeyValue {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

interface StoredV1 {
  v: 1;
  items: SavedSearch[];
}

function isSaved(x: unknown): x is SavedSearch {
  if (typeof x !== 'object' || x === null) return false;
  const s = x as Record<string, unknown>;
  return (
    typeof s.id === 'string' &&
    typeof s.name === 'string' &&
    s.name.trim() !== '' &&
    typeof s.search === 'string' &&
    typeof s.withRange === 'boolean' &&
    typeof s.savedAt === 'number'
  );
}

const byName = (a: SavedSearch, b: SavedSearch) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) || a.savedAt - b.savedAt;

export function problemWords(p: StorageProblem): string {
  switch (p) {
    case 'unavailable':
      return 'This browser does not let the page keep data: saved searches last for this visit only.';
    case 'unreadable':
      return 'The saved searches in this browser could not be read. They are left as they are; new ones last for this visit only.';
    case 'newer':
      return 'The saved searches in this browser were written by a newer page. They are left as they are; new ones last for this visit only.';
    case 'full':
      return "The browser's storage is full or refused the write: the latest change lasts for this visit only.";
  }
}

export class SavedSearches {
  private state: SavedState = { items: [], problem: null };
  private loaded = false;
  /** False when what is stored must not be overwritten (unreadable or newer). */
  private writable = true;
  private listeners = new Set<() => void>();
  private counter = 0;

  constructor(
    private readonly storage: () => KeyValue | null,
    private readonly now: () => number = () => Date.now(),
  ) {}

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  /** Read lazily, so that importing the module touches no storage. */
  get = (): SavedState => {
    if (!this.loaded) this.load();
    return this.state;
  };

  private load(): void {
    this.loaded = true;
    let kv: KeyValue | null;
    let raw: string | null;
    try {
      kv = this.storage();
      raw = kv ? kv.getItem(SAVED_KEY) : null;
    } catch {
      kv = null;
      raw = null;
    }
    if (!kv) {
      this.writable = false;
      this.state = { items: [], problem: 'unavailable' };
      return;
    }
    if (raw === null) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      this.writable = false;
      this.state = { items: [], problem: 'unreadable' };
      return;
    }
    const v = (parsed as { v?: unknown } | null)?.v;
    if (typeof v === 'number' && v > SAVED_VERSION) {
      this.writable = false;
      this.state = { items: [], problem: 'newer' };
      return;
    }
    const items = (parsed as Partial<StoredV1>).items;
    if (v !== SAVED_VERSION || !Array.isArray(items)) {
      this.writable = false;
      this.state = { items: [], problem: 'unreadable' };
      return;
    }
    // A single malformed entry is dropped, not the whole list.
    this.state = { items: items.filter(isSaved).sort(byName), problem: null };
  }

  private commit(items: SavedSearch[]): void {
    const sorted = items.sort(byName);
    let problem = this.state.problem;
    if (this.writable) {
      try {
        const kv = this.storage();
        if (!kv) throw new Error('no storage');
        kv.setItem(SAVED_KEY, JSON.stringify({ v: SAVED_VERSION, items: sorted } satisfies StoredV1));
        problem = null;
      } catch {
        problem = 'full';
      }
    }
    this.state = { items: sorted, problem };
    for (const l of [...this.listeners]) l();
  }

  private newId(): string {
    this.counter += 1;
    return `${this.now().toString(36)}-${this.counter.toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  }

  /** The saved search of that name, ignoring case and outer spaces. */
  find(name: string): SavedSearch | undefined {
    const n = cleanName(name).toLowerCase();
    return this.get().items.find((s) => s.name.toLowerCase() === n);
  }

  /** Saves under `name`; a search of the same name is replaced. Returns the saved entry, or null for an empty name. */
  save(name: string, search: string, withRange: boolean): SavedSearch | null {
    const clean = cleanName(name);
    if (clean === '') return null;
    const prev = this.find(clean);
    const entry: SavedSearch = { id: prev?.id ?? this.newId(), name: clean, search, withRange, savedAt: this.now() };
    this.commit([...this.get().items.filter((s) => s.id !== entry.id), entry]);
    return entry;
  }

  /** False when the name is empty or taken by another entry. */
  rename(id: string, name: string): boolean {
    const clean = cleanName(name);
    if (clean === '') return false;
    const other = this.find(clean);
    if (other && other.id !== id) return false;
    const items = this.get().items.map((s) => (s.id === id ? { ...s, name: clean } : s));
    this.commit(items);
    return true;
  }

  remove(id: string): void {
    this.commit(this.get().items.filter((s) => s.id !== id));
  }
}

export function cleanName(name: string): string {
  return name.trim().replace(/\s+/g, ' ').slice(0, NAME_MAX);
}

// ---------------------------------------------------------------------------
// What is saved and what opening restores

const POSITION: readonly (keyof Address)[] = ['anchor', 'rec', 'around'];

/** The address to keep: never the lab's switches; without the range, nothing tied to an instant either. */
export function searchToSave(address: Address, withRange: boolean): string {
  const d = defaults();
  const a = { ...address } as Record<keyof Address, unknown>;
  for (const k of PARAM_NAMES) if (PARAMS[k].owner === 'lab') a[k] = d[k];
  if (!withRange) {
    a.range = d.range;
    for (const k of POSITION) a[k] = d[k];
  }
  return encodeAddress(a as Address);
}

/**
 * The address that opening `saved` writes over `current`. Without its range, the page's range and its open
 * record stay (a changed question keeps the record, design 3.9) and the list starts afresh.
 */
export function addressToOpen(saved: Pick<SavedSearch, 'search' | 'withRange'>, current: Address): { address: Address; problems: string[] } {
  const { address: s, problems } = decodeAddress(saved.search);
  const out = { ...s } as Record<keyof Address, unknown>;
  for (const k of PARAM_NAMES) if (PARAMS[k].owner === 'lab') out[k] = current[k];
  if (!saved.withRange) {
    out.range = current.range;
    out.rec = current.rec;
    out.around = current.around;
    out.anchor = null;
  }
  return { address: out as Address, problems };
}

/** A name to offer: the conditions and text in short, so that a save is one key away. */
export function suggestName(address: Address): string {
  const parts: string[] = [];
  for (const c of address.w) {
    const short = c.key.split('.').pop() ?? c.key;
    const values = 'values' in c ? c.values.map((v) => v ?? 'no value').join('|') : c.value;
    parts.push(`${short} ${c.op === 'in' ? '=' : c.op === 'not_in' ? '≠' : c.op} ${values}`);
  }
  if (address.q !== '') parts.push(`"${address.q}"`);
  return cleanName(parts.join(', ')) || 'All logs';
}

let store: SavedSearches | null = null;

/** The page's saved searches, in `localStorage`. */
export function savedSearches(): SavedSearches {
  store ??= new SavedSearches(() => (typeof localStorage === 'undefined' ? null : localStorage));
  return store;
}
