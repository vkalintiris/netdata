// The address as the page's state: read from `location`, written with `history`, and the one place that
// resolves a relative range to absolute seconds, once per question (design 2.1, 3.9).

import { useCallback, useSyncExternalStore } from 'react';
import {
  changeOf,
  decodeAddress,
  encodeAddress,
  linkAddress,
  resolveRange,
  type Address,
  type Decoded,
  type Owner,
  type OwnParams,
  type ParamName,
  type ParamsOf,
  PARAMS,
} from './address';
import type { Window } from '../api/wire';

export interface AddressState extends Decoded {
  /** The window of the range, fixed until the range changes, the page goes back or forward, or `refresh`. */
  window: Window;
  /** When `window` was resolved (milliseconds), for "copy link" and live mode. */
  resolvedAt: number;
}

/** The browser bits the store needs; tests pass their own. */
export interface AddressHost {
  search(): string;
  write(search: string, mode: 'push' | 'replace'): void;
  onPop(listener: () => void): () => void;
  now(): number;
}

const browserHost: AddressHost = {
  search: () => window.location.search,
  write: (search, mode) => {
    const url = `${window.location.pathname}${search}${window.location.hash}`;
    if (mode === 'push') window.history.pushState(null, '', url);
    else window.history.replaceState(null, '', url);
  },
  onPop: (l) => {
    window.addEventListener('popstate', l);
    return () => window.removeEventListener('popstate', l);
  },
  now: () => Date.now(),
};

export class AddressStore {
  private state: AddressState;
  private listeners = new Set<() => void>();

  constructor(private readonly host: AddressHost = browserHost) {
    this.state = this.read();
    host.onPop(() => {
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
    for (const k of Object.keys(patch) as ParamName[])
      if (PARAMS[k].owner !== owner) throw new Error(`${owner} may not write ${k}: it belongs to ${PARAMS[k].owner}`);
    const next: Address = { ...this.state.address, ...patch };
    const { changed, mode } = changeOf(this.state.address, next);
    if (!mode) return;
    const rangeChanged = changed.includes('range') || changed.includes('fakenow');
    const now = this.nowFor(next);
    this.state = {
      ...this.state,
      address: next,
      problems: [],
      ...(rangeChanged ? { window: resolveRange(next.range, now), resolvedAt: now } : {}),
    };
    this.host.write(encodeAddress(next, this.state.unknown), mode);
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

  private emit() {
    for (const l of [...this.listeners]) l();
  }
}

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

/** A feature's own parameters and a writer for them only. */
export function useOwnParams<O extends Owner>(owner: O): [OwnParams<O>, (patch: Partial<OwnParams<O>>) => void] {
  const address = useAddress();
  const own = {} as Record<string, unknown>;
  for (const k of Object.keys(PARAMS) as ParamName[]) if (PARAMS[k].owner === owner) own[k] = address[k];
  const set = useCallback((patch: Partial<OwnParams<O>>) => addressStore().set(owner, patch), [owner]);
  return [own as OwnParams<O>, set];
}

export type { ParamsOf };
