// Writes one feature makes to a parameter another feature owns. Each is named for what it does, so that
// the crossing of owners stays visible and in one place. An action that writes several owners writes them
// as one history step (`AddressStore.setMany`).

import type { NanosText } from '../api/wire';
import type { Address } from './address';
import { addressStore } from './store';

/** The list (or a link) opens a record; the record panel owns `rec`. */
export function openRecord(id: string): void {
  addressStore().set('record', { rec: id });
}

export function closeRecord(): void {
  addressStore().set('record', { rec: null, around: null });
}

const NS_PER_S = 1_000_000_000n;

/** Whole seconds of a nanosecond time, rounded down. */
function secondsOf(t: NanosText): number {
  return Number(BigInt(t) / NS_PER_S);
}

/**
 * "Logs of this trace" (design 3.6): the conditions become `trace_id in [id]`, the text is cleared, and the
 * range is an hour on each side of the record's time. One history step.
 */
export function showTraceLogs(traceId: string, t: NanosText): void {
  const s = secondsOf(t);
  addressStore().setMany({
    query: { w: [{ key: 'trace_id', op: 'in', values: [traceId] }], q: '' },
    time: { range: { kind: 'absolute', after: s - 3600, before: s + 3601 } },
  });
}

/** Opens the list at a row id or `t:<nanoseconds>` (or its newest end with `null`); replaces the step. */
export function openListAt(anchor: string | null): void {
  addressStore().set('list', { anchor });
}

/** The chart's drag: an absolute range, as a new history step (Back returns to the range before). */
export function zoomAsHistoryStep(after: number, before: number): void {
  addressStore().set('time', { range: { kind: 'absolute', after, before } });
}

/**
 * A link to a record that still opens the list at the record's time when the record is gone (design 3.7):
 * the shared address (absolute range) with `rec` and `anchor=t:<ns>`.
 */
export function recordLink(id: string, t: NanosText): string {
  const patch: Partial<Address> = { rec: id, anchor: `t:${t}` };
  return addressStore().linkWith(patch);
}

// ---------------------------------------------------------------------------
// A signal, not an address parameter: another part of the page asks the query bar to open its condition
// builder for a field (the fields panel's "add a condition"). The query bar subscribes.

type BuilderListener = (key: string) => void;
const builderListeners = new Set<BuilderListener>();
let pendingBuilderKey: string | null = null;

/** Asks the query bar to open its builder for `key`. Kept until a listener takes it, if none listens yet. */
export function openConditionBuilder(key: string): void {
  if (builderListeners.size === 0) {
    pendingBuilderKey = key;
    return;
  }
  for (const l of [...builderListeners]) l(key);
}

/** The query bar listens; a request made before it listened is delivered at once. Returns the unsubscription. */
export function onOpenConditionBuilder(listener: BuilderListener): () => void {
  builderListeners.add(listener);
  if (pendingBuilderKey !== null) {
    const key = pendingBuilderKey;
    pendingBuilderKey = null;
    listener(key);
  }
  return () => builderListeners.delete(listener);
}
