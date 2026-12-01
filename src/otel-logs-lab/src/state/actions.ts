// Writes one feature makes to a parameter another feature owns. Each is named for what it does, so that
// the crossing of owners stays visible and in one place. An action that writes several owners writes them
// as one history step (`AddressStore.setMany`).

import type { NanosText } from '../api/wire';
import { PARAM_NAMES, PARAMS, type Address, type Owner, type Range } from './address';
import { onlyThis } from './query';
import { addressStore, type ManyPatch } from './store';

/**
 * The list (or a link) opens a record; the record panel owns `rec`. Opening one when none is open adds a
 * history step; moving to another record replaces it.
 */
export function openRecord(id: string): void {
  addressStore().set('record', { rec: id });
}

/** Closes the record (and "around"): goes back when the step on top is the one that opened it, else replaces. */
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
  setRangeAsHistoryStep({ kind: 'absolute', after, before });
}

/** Any range (relative or absolute), as a new history step. */
export function setRangeAsHistoryStep(range: Range): void {
  addressStore().set('time', { range });
}

/**
 * "Widen the range" to `seconds`, as a new history step: a relative range stays relative (and live); an
 * absolute one keeps its end.
 */
export function widenRangeAsHistoryStep(seconds: number): void {
  const r = addressStore().get().address.range;
  setRangeAsHistoryStep(r.kind === 'relative' ? { kind: 'relative', seconds } : { kind: 'absolute', after: r.before - seconds, before: r.before });
}

/**
 * Opens a whole address (a saved search) as one history step. The lab's switches stay as they are: they
 * are the environment, not the search.
 */
export function openAddressAsHistoryStep(address: Address): void {
  const patches: Partial<Record<Owner, Record<string, unknown>>> = {};
  for (const k of PARAM_NAMES) {
    const owner = PARAMS[k].owner;
    if (owner === 'lab') continue;
    (patches[owner] ??= {})[k] = address[k];
  }
  addressStore().setMany(patches as ManyPatch);
}

/** The service's name key; `null` as a value is "no service name". */
export const SERVICE_KEY = 'resource.attributes.service.name';

/**
 * From services at a glance to the logs of one service, as one history step: the logs view, and the
 * service condition becomes `in [service]` (other conditions stay).
 */
export function showServiceLogs(service: string | null): void {
  const s = addressStore();
  s.setMany({ frame: { main: 'logs' }, query: { w: onlyThis(s.get().address.w, SERVICE_KEY, service) } });
}

/** Switches the main area between the logs and services at a glance (replaces the step). */
export function showView(main: Address['main']): void {
  addressStore().set('frame', { main });
}

/**
 * Opens a view over the list (a `listview` contribution's `view`), or closes it with `null`. Opening adds a
 * history step; closing goes back when that step is still on top (the store's rule for opening parameters).
 */
export function openListView(view: string | null): void {
  addressStore().set('frame', { lv: view });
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
