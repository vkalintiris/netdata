// What the answers to the current question say about the query itself, for the query bar's chips (design
// 3.2): the conditions the plugin answered by reading rows (`status.searched`) and a refusal's `at`. The
// list and the statistics own those answers; they publish here, the query bar reads.
//
// The list publishes from its `useParts` view with one line, `usePublishOutcome('list', query, view)`.
// The statistics coordinator publishes by itself, under the source `stats`.

import { useEffect, useMemo, useSyncExternalStore } from 'react';
import { isTransient } from '../api/client';
import type { PartState } from '../api/parts';
import type { Condition, Query } from '../api/wire';
import { encodeCondition } from './address';

export interface Refusal {
  code: string;
  message: string;
  /** A JSON pointer into the request, such as `/query/where/1`; empty when the plugin named nothing. */
  at: string;
}

export interface Outcome {
  /** The query the answer was to: marks apply only while the bar shows the same conditions and text. */
  query: Query;
  /** `status.searched`: keys, and `text` for the free text. */
  searched: string[];
  /** The plugin's refusal (HTTP 400) of this query. */
  refusal: Refusal | null;
  /** Present while the source's answers fail (any failure, the refusal included), for page-wide notices. */
  failure?: { message: string; transient: boolean };
}

const outcomes = new Map<string, Outcome>();
const listeners = new Set<() => void>();
const signatures = new Map<string, string>();
let version = 0;

function emit() {
  version++;
  for (const l of [...listeners]) l();
}

export const outcomeStore = {
  /** Publishes (or with `null` withdraws) what one source's answers say; an unchanged outcome emits nothing. */
  publish(source: string, o: Outcome | null): void {
    const sig = o ? JSON.stringify(o) : '';
    if ((signatures.get(source) ?? '') === sig) return;
    if (o) {
      outcomes.set(source, o);
      signatures.set(source, sig);
    } else {
      outcomes.delete(source);
      signatures.delete(source);
    }
    emit();
  },
  clear(): void {
    outcomes.clear();
    signatures.clear();
    emit();
  },
  all(): Outcome[] {
    return [...outcomes.values()];
  },
  /** Outcomes by source. */
  entries(): [string, Outcome][] {
    return [...outcomes.entries()];
  },
  subscribe(l: () => void): () => void {
    listeners.add(l);
    return () => listeners.delete(l);
  },
  version(): number {
    return version;
  },
};

/** What a `rows` or `stats` view says about its query. */
export function outcomeOf(query: Query, view: { state: PartState; searched: string[] }): Outcome {
  const s = view.state;
  const refusal =
    s.kind === 'failed' && s.failure.kind === 'rejected'
      ? { code: s.failure.error.code, message: s.failure.error.message, at: s.failure.error.at ?? '' }
      : null;
  const o: Outcome = { query, searched: view.searched, refusal };
  if (s.kind === 'failed') o.failure = { message: s.message, transient: isTransient(s.failure) };
  return o;
}

/** One line for the list: publishes what its answers say about the query. */
export function usePublishOutcome(source: string, query: Query | null, view: { state: PartState; searched: string[] }): void {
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
  /** The refusal of a condition (its code and the server's message), by the condition's encoding: `Chip`'s `error`. */
  refusals: Map<string, Refusal>;
  /**
   * The server's message alone, by the condition's encoding. The former form, kept for the query bar until it
   * passes `refusals` to its chips; a chip given a bare message shows it as before, not in plain words.
   */
  refused: Map<string, string>;
  /** A refusal of the free text. */
  textRefused: string | null;
  /** A refusal that names no condition or text the bar shows. */
  other: string | null;
}

/** Marks for the bar's conditions and text from the outcomes that answer them. */
export function marksFor(where: Condition[], text: Query['text'], all: Iterable<Outcome>): Marks {
  const m: Marks = { searched: new Set(), refusals: new Map(), refused: new Map(), textRefused: null, other: null };
  for (const o of all) {
    if (!sameConditions(o.query.where, where) || !sameText(o.query.text, text)) continue;
    for (const k of o.searched) m.searched.add(k);
    if (!o.refusal) continue;
    const cond = /^\/query\/where\/(\d+)(?:\/|$)/.exec(o.refusal.at);
    const c = cond ? o.query.where[Number(cond[1])] : undefined;
    if (c) {
      m.refusals.set(encodeCondition(c), o.refusal);
      m.refused.set(encodeCondition(c), o.refusal.message);
    }
    else if (o.refusal.at.startsWith('/query/text')) m.textRefused = o.refusal.message;
    else m.other = o.refusal.message;
  }
  return m;
}

/** The marks for the conditions and text the bar shows. */
export function useMarks(where: Condition[], text: Query['text']): Marks {
  const v = useSyncExternalStore(outcomeStore.subscribe, outcomeStore.version, outcomeStore.version);
  return useMemo(() => {
    void v;
    return marksFor(where, text, outcomeStore.all());
  }, [where, text, v]);
}

/** A failing source: `list`, `stats`, or another publisher. */
export interface SourceFailure {
  source: string;
  message: string;
  transient: boolean;
}

/** The failures of the current parts, page-wide: every publishing source whose answers fail now. */
export function failuresOf(entries: Iterable<[string, Outcome]>): SourceFailure[] {
  const out: SourceFailure[] = [];
  for (const [source, o] of entries) if (o.failure) out.push({ source, ...o.failure });
  return out;
}

export function useFailures(): SourceFailure[] {
  const v = useSyncExternalStore(outcomeStore.subscribe, outcomeStore.version, outcomeStore.version);
  return useMemo(() => {
    void v;
    return failuresOf(outcomeStore.entries());
  }, [v]);
}
