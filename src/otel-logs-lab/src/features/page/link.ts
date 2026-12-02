// "Copy link" (design 3.7): the address to send to someone else. By default the range is made absolute and
// the list stays anchored where it is, so the receiver asks the same window and sees the same rows. The
// second choice keeps a relative range, so the receiver follows the present instead; an anchor would pin
// that link to rows that slide out of view, so it is left out.

import { encodeAddress, linkAddress, type Address } from '../../state/address';
import type { AddressState } from '../../state/store';

export type LinkKind = 'exact' | 'live';

/** Whether the page follows live: a relative range, newest first, not paused. */
export function isLive(a: Address): boolean {
  return a.range.kind === 'relative' && a.order === 'newest' && !a.paused;
}

/**
 * The query string (with `?`) of a link of `kind` to the page in `state`. While live, the list and the chart
 * have slid past the instant the question was resolved: an exact link takes the range at `nowMs`, the page's
 * clock, so that the receiver sees what the sender saw.
 */
export function linkSearch(state: Pick<AddressState, 'address' | 'unknown' | 'resolvedAt'>, kind: LinkKind, nowMs: number = state.resolvedAt): string {
  if (kind === 'exact') return encodeAddress(linkAddress(state.address, isLive(state.address) ? nowMs : state.resolvedAt), state.unknown);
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

/** A clipboard write that has not settled by then is taken as refused (seen: a write that never settles). */
export const COPY_WAIT_MS = 2000;

/** Writes `text` to the clipboard; false when the browser refuses, has no clipboard, or does not answer. */
export async function copyText(text: string, waitMs = COPY_WAIT_MS): Promise<boolean> {
  try {
    if (!navigator.clipboard) return false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const late = new Promise<boolean>((r) => (timer = setTimeout(() => r(false), waitMs)));
    const done = navigator.clipboard.writeText(text).then(
      () => true,
      () => false,
    );
    const ok = await Promise.race([done, late]);
    clearTimeout(timer);
    return ok;
  } catch {
    return false;
  }
}
