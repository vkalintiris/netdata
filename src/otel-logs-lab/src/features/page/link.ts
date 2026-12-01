// "Copy link" (design 3.7): the address to send to someone else. By default the range is made absolute and
// the list stays anchored where it is, so the receiver asks the same window and sees the same rows. The
// second choice keeps a relative range, so the receiver follows the present instead; an anchor would pin
// that link to rows that slide out of view, so it is left out.

import { encodeAddress, linkAddress, type Address } from '../../state/address';
import type { AddressState } from '../../state/store';

export type LinkKind = 'exact' | 'live';

/** The query string (with `?`) of a link of `kind` to the page in `state`. */
export function linkSearch(state: Pick<AddressState, 'address' | 'unknown' | 'resolvedAt'>, kind: LinkKind): string {
  if (kind === 'exact') return encodeAddress(linkAddress(state.address, state.resolvedAt), state.unknown);
  const live: Address = state.address.range.kind === 'relative' ? { ...state.address, anchor: null } : state.address;
  return encodeAddress(live, state.unknown);
}

/** Whether "with a live range" differs from the exact link: only a relative range can stay live. */
export function hasLiveChoice(state: Pick<AddressState, 'address'>): boolean {
  return state.address.range.kind === 'relative';
}

export function linkUrl(search: string, loc: Pick<Location, 'origin' | 'pathname'> = window.location): string {
  return `${loc.origin}${loc.pathname}${search}`;
}

/** Writes `text` to the clipboard; false when the browser refuses or has no clipboard. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (!navigator.clipboard) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
