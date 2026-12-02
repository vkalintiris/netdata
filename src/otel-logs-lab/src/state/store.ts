// The address as the page's state: read from `location`, written with `history`, and the one place that
// resolves a relative range to absolute seconds, once per question (design 2.1, 3.9).

import { useCallback, useRef, useSyncExternalStore } from 'react';
import {
  changeOf,
  decodeAddress,
  encodeAddress,
  endingListViews,
  linkAddress,
  resolveRange,
  type Address,
  type Decoded,
  type Owner,
  type OwnParams,
  type ParamName,
  type ParamsOf,
  PARAMS,
  paramEquals,
} from './address';
import { isNanosText, type NanosText, type Window } from '../api/wire';
import { rowsStore } from './rows';

export interface AddressState extends Decoded {
  /** The window of the range, fixed until the range changes, the page goes back or forward, or `refresh`. */
  window: Window;
  /** When `window` was resolved (milliseconds), for "copy link" and live mode. */
  resolvedAt: number;
}

/**
 * Parameters that open something the user navigates to (a record, the "around" view, a view over the
 * list). Opening one from none adds a history step tagged with it; changing it while open replaces; closing
 * goes back when the step on top is the one that opened it, else replaces.
 */
export const OPENING_PARAMS = ['rec', 'around', 'lv'] as const satisfies readonly ParamName[];
type Opening = (typeof OPENING_PARAMS)[number];

/** The browser bits the store needs; tests pass their own. */
export interface AddressHost {
  search(): string;
  /** `opener`: the opening parameter that added this step, kept on the entry (replaces keep it). */
  write(search: string, mode: 'push' | 'replace', opener?: string | null): void;
  onPop(listener: () => void): () => void;
  now(): number;
  /** The opening parameter that added the current step, if any. */
  opener?(): string | null;
  /** Goes one step back (the browser's Back). */
  back?(): void;
}

const openerOfState = (st: unknown): string | null =>
  typeof st === 'object' && st !== null && typeof (st as { opener?: unknown }).opener === 'string' ? (st as { opener: string }).opener : null;

const browserHost: AddressHost = {
  search: () => window.location.search,
  write: (search, mode, opener = null) => {
    const url = `${window.location.pathname}${search}${window.location.hash}`;
    const state = opener ? { opener } : null;
    if (mode === 'push') window.history.pushState(state, '', url);
    else window.history.replaceState(state, '', url);
  },
  opener: () => openerOfState(window.history.state),
  back: () => window.history.back(),
  onPop: (l) => {
    window.addEventListener('popstate', l);
    return () => window.removeEventListener('popstate', l);
  },
  now: () => Date.now(),
};

export class AddressStore {
  private state: AddressState;
  private listeners = new Set<() => void>();

  /** Set while going back to close something: the address to keep once the step below is shown. */
  private afterBack: { address: Address; unknown: [string, string][] } | null = null;

  constructor(private readonly host: AddressHost = browserHost) {
    this.state = this.read();
    host.onPop(() => {
      if (this.afterBack) {
        // Closing by Back: the step below is the one before the opening; the changes made since the opening
        // (all of them replaced the top step) are kept on it.
        const keep = this.afterBack;
        this.afterBack = null;
        this.host.write(encodeAddress(keep.address, keep.unknown), 'replace', this.host.opener?.() ?? null);
      }
      // Back and forward restore the address; a relative range means "now" again.
      this.state = this.read();
      this.emit();
    });
  }

  /** The fake plugin's frozen clock (`fakenow`) is the page's clock too, so relative ranges ask where its data is. */
  private nowFor(a: Address): number {
    const frozen = Number(a.fakenow);
    return a.fakenow !== '' && Number.isFinite(frozen) && frozen > 0 ? frozen : this.host.now();
  }

  private read(): AddressState {
    const decoded = decodeAddress(this.host.search());
    const now = this.nowFor(decoded.address);
    return { ...decoded, window: resolveRange(decoded.address.range, now), resolvedAt: now };
  }

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): AddressState => this.state;

  /** Writes parameters of one owner. A change of range, conditions or text adds a history step. */
  set<O extends Owner>(owner: O, patch: Partial<OwnParams<O>>): void {
    this.setMany({ [owner]: patch } as ManyPatch);
  }

  /**
   * Writes several owners' parameters as one history step: it pushes when any changed parameter pushes,
   * and replaces otherwise. For named actions that cross owners (`state/actions.ts`).
   */
  setMany(patches: ManyPatch): void {
    let next: Address = this.state.address;
    for (const [owner, patch] of Object.entries(patches) as [Owner, Record<string, unknown> | undefined][]) {
      if (!patch) continue;
      for (const k of Object.keys(patch) as ParamName[])
        if (PARAMS[k].owner !== owner) throw new Error(`${owner} may not write ${k}: it belongs to ${PARAMS[k].owner}`);
      next = { ...next, ...patch };
    }
    const prev = this.state.address;
    next = endingListViews(prev, next);
    if (!patches.list || !('anchor' in patches.list)) next = this.keepPlace(prev, next);
    const { changed, mode: paramMode } = changeOf(prev, next);
    if (!paramMode) return;
    const opened = OPENING_PARAMS.find((k) => changed.includes(k) && prev[k] === null && next[k] !== null) ?? null;
    const closed = OPENING_PARAMS.filter((k) => changed.includes(k) && prev[k] !== null && next[k] === null);
    const top = this.host.opener?.() ?? null;
    const mode = paramMode === 'push' || opened ? 'push' : 'replace';
    // Close by going back only when nothing else asks a step and the step on top opened what is closed.
    const goBack = mode === 'replace' && !!this.host.back && top !== null && (closed as string[]).includes(top);
    // Unchanged parameters keep their values' identity, so that readers of them alone do not re-render.
    const kept: Record<string, unknown> = { ...this.state.address };
    for (const k of changed) kept[k] = next[k];
    next = kept as Address;
    const rangeChanged = changed.includes('range') || changed.includes('fakenow');
    const now = this.nowFor(next);
    this.state = {
      ...this.state,
      address: next,
      // The notice about a broken or newer link stays until the user dismisses it, or Back and Forward
      // read another address.
      ...(rangeChanged ? { window: resolveRange(next.range, now), resolvedAt: now } : {}),
    };
    if (goBack) {
      this.afterBack = { address: next, unknown: this.state.unknown };
      this.host.back!();
    } else this.host.write(encodeAddress(next, this.state.unknown), mode, mode === 'push' ? (opened as Opening | null) : top);
    this.emit();
  }

  /**
   * A place in time does not depend on the conditions: while the list stands at an anchor, a change of the
   * conditions or the text keeps the anchor's time (a row's anchor becomes that row's time, since the row may
   * not match any more). A change of range keeps the anchor when the new window holds its time, else drops it.
   */
  private keepPlace(prev: Address, next: Address): Address {
    if (prev.anchor === null) return next;
    const filtered = FILTER_PARAMS.some((k) => !paramEquals(k, prev[k] as never, next[k] as never));
    const ranged = !paramEquals('range', prev.range, next.range);
    if (!filtered && !ranged) return next;
    const t = anchorTime(prev.anchor);
    if (t === null) return filtered ? { ...next, anchor: null } : next;
    if (ranged) {
      const w = resolveRange(next.range, this.nowFor(next));
      const ns = BigInt(t);
      if (ns < BigInt(w.after) * 1_000_000_000n || ns >= BigInt(w.before) * 1_000_000_000n) return { ...next, anchor: null };
    }
    return filtered ? { ...next, anchor: `t:${t}` } : next;
  }

  /** The user dismissed the notice about the parts of the address that could not be read. */
  dismissProblems(): void {
    if (this.state.problems.length === 0) return;
    this.state = { ...this.state, problems: [] };
    this.emit();
  }

  /** Resolves a relative range again (live mode, a retry by the user). */
  refresh(): void {
    const now = this.nowFor(this.state.address);
    this.state = { ...this.state, window: resolveRange(this.state.address.range, now), resolvedAt: now };
    this.emit();
  }

  /** The address to share: absolute range, the list's anchor. */
  link(anchor?: string | null): string {
    return encodeAddress(linkAddress(this.state.address, this.state.resolvedAt, anchor), this.state.unknown);
  }

  /** The shared address with some parameters set (a link to a record: `rec` and the list's anchor). */
  linkWith(patch: Partial<Address>): string {
    const linked = linkAddress(this.state.address, this.state.resolvedAt);
    return encodeAddress({ ...linked, ...patch }, this.state.unknown);
  }

  /** The page's clock in milliseconds: the fake plugin's frozen `fakenow` when set, else the real time. */
  now(): number {
    return this.nowFor(this.state.address);
  }

  private emit() {
    for (const l of [...this.listeners]) l();
  }
}

/** The parameters that filter the records: the conditions and the text. */
const FILTER_PARAMS = ['w', 'q', 'qs', 'qm'] as const satisfies readonly ParamName[];

/** The time of the list's anchor: a `t:<ns>` anchor's own, a row's from the loaded rows, else unknown. */
function anchorTime(anchor: string): NanosText | null {
  if (anchor.startsWith('t:')) return isNanosText(anchor.slice(2)) ? anchor.slice(2) : null;
  return rowsStore().rowById(anchor)?.row.t ?? null;
}

/** Patches per owner, each limited to that owner's parameters. */
export type ManyPatch = { [O in Owner]?: Partial<OwnParams<O>> };

let store: AddressStore | null = null;

export function addressStore(): AddressStore {
  store ??= new AddressStore();
  return store;
}

/** Everything in the address, read-only. */
export function useAddressState(): AddressState {
  const s = addressStore();
  return useSyncExternalStore(s.subscribe, s.get, s.get);
}

export function useAddress(): Address {
  return useAddressState().address;
}

/**
 * Some parameters, read-only; re-renders only when one of them changes (a write of `anchor` does not
 * re-render a reader of `rec`). The result keeps its identity while they are unchanged.
 */
export function useAddressParams<K extends ParamName>(...names: K[]): Pick<Address, K> {
  const s = addressStore();
  const key = names.join(',');
  const cache = useRef<{ key: string; a: Address; v: Pick<Address, K> } | null>(null);
  const get = () => {
    const a = s.get().address;
    const c = cache.current;
    if (c && c.key === key && c.a === a) return c.v;
    if (c && c.key === key && names.every((n) => Object.is(c.v[n], a[n]))) {
      cache.current = { key, a, v: c.v };
      return c.v;
    }
    const v = {} as Pick<Address, K>;
    for (const n of names) v[n] = a[n];
    cache.current = { key, a, v };
    return v;
  };
  return useSyncExternalStore(s.subscribe, get, get);
}

/** One parameter, read-only; re-renders only when it changes. */
export function useAddressParam<K extends ParamName>(name: K): Address[K] {
  return useAddressParams(name)[name];
}

const ownNames = (owner: Owner) => (Object.keys(PARAMS) as ParamName[]).filter((k) => PARAMS[k].owner === owner);

/** A feature's own parameters and a writer for them only; re-renders only when they change. */
export function useOwnParams<O extends Owner>(owner: O): [OwnParams<O>, (patch: Partial<OwnParams<O>>) => void] {
  const own = useAddressParams(...ownNames(owner));
  const set = useCallback((patch: Partial<OwnParams<O>>) => addressStore().set(owner, patch), [owner]);
  return [own as unknown as OwnParams<O>, set];
}

export type { ParamsOf };
