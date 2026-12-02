// Writes one feature makes to a parameter another feature owns. Each is named for what it does, so that
// the crossing of owners stays visible and in one place. An action that writes several owners writes them
// as one history step (`AddressStore.setMany`).

import { nanosToSeconds, parseNanos, type Condition, type NanosText } from '../api/wire';
import { encodeAddress, linkAddress, PARAM_NAMES, PARAMS, paramEquals, type Address, type Owner, type Range } from './address';
import { combineConditions, onlyThis, replaceCondition, type Combination } from './query';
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

/**
 * "Go to time": the list opens at `anchor` (a row id or `t:<nanoseconds>`) under `range`, in one write. A new
 * range is one history step (Back returns to the range and the place before); the same range is resolved
 * again (the instant may be newer than the resolved window) and the place replaces the step.
 */
export function goToTimeAsHistoryStep(range: Range, anchor: string): void {
  const s = addressStore();
  if (paramEquals('range', s.get().address.range, range)) {
    s.refresh();
    openListAt(anchor);
    return;
  }
  s.setMany({ time: { range }, list: { anchor } });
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
  // Coming from another view is not a change of conditions under a place: the list opens at its start,
  // not at a place kept from an earlier look at the logs.
  // It ends the views over the list also when the conditions stay as they were (Q-D36).
  s.setMany({
    frame: { main: 'logs', lv: null },
    query: { w: onlyThis(s.get().address.w, SERVICE_KEY, service) },
    list: { anchor: null },
    record: { around: null },
  });
}

/**
 * The free text is searched in every field, not only the body (a body search that found nothing: an id is
 * more often in an attribute). The scope is the query bar's `qs`; one history step.
 */
export function searchAllFields(): void {
  addressStore().setMany({ query: { qs: 'all' } });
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

/** The `lv` name of the view around a record (the record feature's `listview` contribution). */
export const AROUND_VIEW = 'around';

/**
 * The value of `around`: `<source key>:<record id>`. The source keys (`k8s.pod.name`, `container.id`,
 * `service.instance.id`, `host.name`, `service`) hold no `:`, so the id, which may, is the rest.
 */
export function aroundParam(source: string, id: string): string {
  return `${source}:${id}`;
}

/**
 * Opens the view around record `id` with the lines of `source`: `lv` and `around` in one write, one history
 * step whose opener is `around`, so that Back (or `closeAroundView`) returns to the list as it was.
 * `closeRecord` (narrow windows, where the panel would cover the view) closes the record in the same step.
 */
export function openAroundView(source: string, id: string, closeRecord = false): void {
  addressStore().setMany({ frame: { lv: AROUND_VIEW }, record: { around: aroundParam(source, id), ...(closeRecord ? { rec: null } : {}) } });
}

/** Closes the view around a record: goes back when the step on top is the one that opened it, else replaces. */
export function closeAroundView(): void {
  addressStore().setMany({ frame: { lv: null }, record: { around: null } });
}

/**
 * Closes the view over the list and adds `condition` to the page's, in one history step (Back returns to the
 * view). `combine` (the default) follows `combineConditions`: a condition of a slot the page already has is
 * combined with it; when that matches nothing or cannot be made (`contains` with `contains`), nothing is
 * written and the combination says why. `replace` puts the condition in place of the page's one of its slot.
 * Returns what was written (or why not).
 */
export function closeListViewAddingCondition(condition: Condition, how: 'combine' | 'replace' = 'combine'): Combination {
  const s = addressStore();
  const w = s.get().address.w;
  const combined: Combination = how === 'replace' ? { kind: 'where', where: replaceCondition(w, condition) } : combineConditions(w, [condition]);
  if (combined.kind === 'where') s.setMany({ frame: { lv: null }, query: { w: combined.where } });
  return combined;
}

/**
 * A link to a record that still opens the list at the record's time when the record is gone (design 3.7):
 * the shared address (absolute range) with `rec` and `anchor=t:<ns>`.
 */
export function recordLink(id: string, t: NanosText): string {
  const s = addressStore().get();
  return encodeAddress(recordLinkAddress(s.address, s.resolvedAt, { id, t }), s.unknown);
}

/** The range a link gives a record outside the page's window: an hour on each side of it. */
export const LINK_MARGIN = 3600;

/**
 * The address to share: the range made absolute and the list anchored at the record's time (so the list
 * opens around it, also when the record is gone; design 3.7). When the record is outside the page's window
 * (opened from a link, from the view around a record, or arrived while live slid the window past the
 * question's), the range becomes an hour on each side of it.
 */
export function recordLinkAddress(a: Address, resolvedAtMs: number, row: { id: string; t: NanosText }): Address {
  const linked = linkAddress({ ...a, rec: row.id }, resolvedAtMs, `t:${row.t}`);
  const s = nanosToSeconds(parseNanos(row.t));
  const r = linked.range;
  if (r.kind === 'absolute' && (s < r.after || s >= r.before))
    return { ...linked, range: { kind: 'absolute', after: s - LINK_MARGIN, before: s + LINK_MARGIN + 1 } };
  return linked;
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
