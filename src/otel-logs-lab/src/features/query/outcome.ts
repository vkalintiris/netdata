// Local adapter: what the answers to the current question say about the query itself, for the chips.
// `status.searched` and a 400's `at` arrive in the list's and the chart's `useParts` views, which the query
// bar cannot see. This store belongs in `src/state/` with the list and the chart publishing into it
// (`usePublishOutcome`); until then nothing publishes and the bar shows no marks.

import { useEffect, useMemo, useSyncExternalStore } from 'react';
import type { PartsView } from '../../api/useParts';
import type { Condition, Query } from '../../api/wire';
import { encodeCondition } from '../../state/address';

export interface Outcome {
  /** The query the answer was to: marks apply only while the bar shows the same conditions and text. */
  query: Query;
  /** `status.searched`: keys, and `text` for the free text. */
  searched: string[];
  /** The plugin's refusal (HTTP 400) of this query. */
  refusal: { message: string; at: string } | null;
}

const outcomes = new Map<string, Outcome>();
const listeners = new Set<() => void>();
let version = 0;

function emit() {
  version++;
  for (const l of [...listeners]) l();
}

export const outcomeStore = {
  publish(source: string, o: Outcome | null): void {
    if (o) outcomes.set(source, o);
    else outcomes.delete(source);
    emit();
  },
  clear(): void {
    outcomes.clear();
    emit();
  },
};

/** What a `rows` or `stats` view says about its query. */
export function outcomeOf(query: Query, view: Pick<PartsView<unknown>, 'state' | 'searched'>): Outcome {
  const s = view.state;
  const refusal = s.kind === 'failed' && s.failure.kind === 'rejected' ? { message: s.failure.error.message, at: s.failure.error.at ?? '' } : null;
  return { query, searched: view.searched, refusal };
}

/** One line for the list and the chart: publishes what their answers say about the query. */
export function usePublishOutcome(source: string, query: Query | null, view: Pick<PartsView<unknown>, 'state' | 'searched'>): void {
  const o = query ? outcomeOf(query, view) : null;
  const sig = o ? JSON.stringify(o) : '';
  useEffect(() => {
    outcomeStore.publish(source, sig === '' ? null : (JSON.parse(sig) as Outcome));
  }, [source, sig]);
  useEffect(() => () => outcomeStore.publish(source, null), [source]);
}

const sameConditions = (a: Condition[], b: Condition[]) =>
  a.length === b.length && a.every((c, i) => encodeCondition(c) === encodeCondition(b[i]!));

const sameText = (a: Query['text'], b: Query['text']) =>
  (a?.value ?? '') === (b?.value ?? '') && (!a || (a.match === b?.match && a.scope === b?.scope));

export interface Marks {
  /** Keys the plugin searched by reading rows; `text` for the free text. */
  searched: Set<string>;
  /** Server messages per condition, by its encoding. */
  refused: Map<string, string>;
  /** A refusal of the free text. */
  textRefused: string | null;
  /** A refusal that names no condition or text the bar shows. */
  other: string | null;
}

/** Marks for the bar's conditions and text from the outcomes that answer them. */
export function marksFor(where: Condition[], text: Query['text'], all: Iterable<Outcome>): Marks {
  const m: Marks = { searched: new Set(), refused: new Map(), textRefused: null, other: null };
  for (const o of all) {
    if (!sameConditions(o.query.where, where) || !sameText(o.query.text, text)) continue;
    for (const k of o.searched) m.searched.add(k);
    if (!o.refusal) continue;
    const cond = /^\/query\/where\/(\d+)(?:\/|$)/.exec(o.refusal.at);
    const c = cond ? o.query.where[Number(cond[1])] : undefined;
    if (c) m.refused.set(encodeCondition(c), o.refusal.message);
    else if (o.refusal.at.startsWith('/query/text')) m.textRefused = o.refusal.message;
    else m.other = o.refusal.message;
  }
  return m;
}

export function useMarks(where: Condition[], text: Query['text']): Marks {
  const v = useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => version,
  );
  return useMemo(() => {
    void v;
    return marksFor(where, text, outcomes.values());
  }, [where, text, v]);
}
