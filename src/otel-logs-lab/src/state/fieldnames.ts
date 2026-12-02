// The field names of the range, asked once and shared (design 2.6). On the real plugin every `fields` call
// that reaches the present reads the not yet indexed records of every stream being written, so the page
// asks once per (window, tenant, service conditions), with no `term`, and searches the answer locally:
// the query bar's name completion and the fields panel's "all fields" read the same answer.
//
// Lazily: nothing is asked until a consumer needs the names (`useFieldNames(true)`). A change of question
// while nobody needs them waits until someone does.

import { createContext, createElement, useContext, useEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { Transport } from '../api/client';
import { PartsRunner, fieldsSpec, questionKey, type Clock, type FieldsAcc, type PartState, type PartsSnapshot } from '../api/parts';
import { useParts, usePartsEnv } from '../api/useParts';
import type { Condition, FieldInfo, FieldsRequest, Issue, Query } from '../api/wire';
import { fieldLevel, shortName, type FieldLevel } from '../lib/fieldpath';
import { useQuery } from './query';

/** Names one answer may hold (the plugin allows 50,000). */
export const NAMES_LIMIT = 20_000;

const SERVICE_KEYS = ['resource.attributes.service.name', 'resource.attributes.service.namespace'];

/** The one `fields` request of a query: its window, tenant and only the conditions the plugin accepts. */
export function fieldNamesRequest(q: Query): FieldsRequest {
  const where = q.where.filter((c): c is Extract<Condition, { values: unknown }> => SERVICE_KEYS.includes(c.key) && (c.op === 'in' || c.op === 'not_in'));
  const req: FieldsRequest = { op: 'fields', after: q.after, before: q.before, limit: NAMES_LIMIT };
  if (q.tenant !== undefined) req.tenant = q.tenant;
  if (where.length > 0) req.where = where;
  return req;
}

export interface FieldName extends FieldInfo {
  /** The name shown (the end of the path) and the level it lives at. */
  short: string;
  level: FieldLevel;
}

export interface FieldNamesView {
  /** The key of the `fields` question this view answers; `null` before any. */
  question: string | null;
  state: PartState;
  /** Sorted as the plugin sorts: by services (most first), then key. */
  names: readonly FieldName[];
  /** Services in the files read. */
  services: number;
  matched: number;
  /** More names exist than `NAMES_LIMIT`: the list, and so the search, may miss some. */
  truncated: boolean;
  parts: number;
  coveredFraction: number;
  estimateMs: number | null;
  issues: Issue[];
  hasMore: boolean;
  /** Names whose short name or path contains `term` (case-insensitive), best matches first. */
  search(term: string, limit?: number): FieldName[];
  stop(): void;
  continue(): void;
  retry(): void;
}

/** What the search needs, computed once per answer. */
class NameIndex {
  readonly names: FieldName[];
  private readonly keys: string[];
  private readonly shorts: string[];

  constructor(fields: readonly FieldInfo[]) {
    this.names = fields.map((f) => ({ ...f, short: shortName(f.key), level: fieldLevel(f.key) }));
    this.keys = this.names.map((n) => n.key.toLowerCase());
    this.shorts = this.names.map((n) => n.short.toLowerCase());
  }

  /**
   * In order: the short name equals the term, starts with it, the path starts with it, the short name
   * contains it, the path contains it; within each, the plugin's order (most services first).
   */
  search(term: string, limit = 50): FieldName[] {
    const t = term.trim().toLowerCase();
    if (t === '') return this.names.slice(0, limit);
    const ranks: number[][] = [[], [], [], [], []];
    for (let i = 0; i < this.names.length; i++) {
      const s = this.shorts[i]!;
      const k = this.keys[i]!;
      if (s === t) ranks[0]!.push(i);
      else if (s.startsWith(t)) ranks[1]!.push(i);
      else if (k.startsWith(t)) ranks[2]!.push(i);
      else if (s.includes(t)) ranks[3]!.push(i);
      else if (k.includes(t)) ranks[4]!.push(i);
    }
    const out: FieldName[] = [];
    for (const r of ranks)
      for (const i of r) {
        if (out.length >= limit) return out;
        out.push(this.names[i]!);
      }
    return out;
  }
}

const EMPTY_INDEX = new NameIndex([]);

/** `fields` (and so the search below) ranks these names as the shared search does. */
export function searchNames(fields: readonly FieldInfo[], term: string, limit = 50): FieldName[] {
  return new NameIndex(fields).search(term, limit);
}

export interface FieldNamesOptions {
  transport: Transport;
  clock?: Clock;
}

export class FieldNamesStore {
  private readonly runner: PartsRunner<'fields', FieldsAcc>;
  private request: FieldsRequest | null = null;
  private demand = 0;
  private listeners = new Set<() => void>();
  private snap: FieldNamesView;
  private index: { data: FieldsAcc | null; index: NameIndex } = { data: null, index: EMPTY_INDEX };

  constructor(opts: FieldNamesOptions) {
    // No settled cache: names are not split by time in a way that would let a later answer reuse parts.
    this.runner = new PartsRunner(fieldsSpec, { transport: opts.transport, ...(opts.clock ? { clock: opts.clock } : {}) });
    this.runner.subscribe(() => this.rebuild());
    this.snap = this.view(this.runner.getSnapshot());
  }

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): FieldNamesView => this.snap;

  /** The page's query; only its window, tenant and service conditions matter. */
  setQuery(q: Query): void {
    const req = fieldNamesRequest(q);
    if (this.request && questionKey('fields', req) === questionKey('fields', this.request)) return;
    this.request = req;
    if (this.demand > 0) this.runner.ask(req);
    else this.runner.clear();
    this.rebuild();
  }

  /** A consumer needs the names; returns its release. The first need asks. */
  need(): () => void {
    this.demand++;
    if (this.request) this.runner.ask(this.request);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.demand--;
    };
  }

  dispose(): void {
    this.runner.dispose();
    this.request = null;
  }

  private rebuild(): void {
    this.snap = this.view(this.runner.getSnapshot());
    for (const l of [...this.listeners]) l();
  }

  private view(s: PartsSnapshot<FieldsAcc>): FieldNamesView {
    if (this.index.data !== s.data) this.index = { data: s.data, index: s.data ? new NameIndex(s.data.fields) : EMPTY_INDEX };
    const index = this.index.index;
    const runner = this.runner;
    return {
      question: s.key,
      state: s.state,
      names: index.names,
      services: s.data?.services ?? 0,
      matched: s.data?.matched ?? 0,
      truncated: s.data?.truncated ?? false,
      parts: s.parts,
      coveredFraction: s.coveredFraction,
      estimateMs: s.estimateMs,
      issues: s.issues,
      hasMore: s.hasMore,
      search: (term, limit) => index.search(term, limit),
      stop: () => runner.stop(),
      continue: () => runner.continue(),
      retry: () => runner.retry(),
    };
  }
}

// ---------------------------------------------------------------------------
// React

const StoreContext = createContext<FieldNamesStore | null>(null);

export function FieldNamesProvider({ children }: { children: ReactNode }) {
  const env = usePartsEnv();
  const [store] = useState(() => new FieldNamesStore({ transport: env.transport, ...(env.clock ? { clock: env.clock } : {}) }));
  const query = useQuery();
  useEffect(() => store.setQuery(query), [store, query]);
  useEffect(() => () => store.dispose(), [store]);
  return createElement(StoreContext.Provider, { value: store }, children);
}

const PENDING: Omit<FieldNamesView, 'question'> = {
  state: { kind: 'idle' },
  names: [],
  services: 0,
  matched: 0,
  truncated: false,
  parts: 0,
  coveredFraction: 0,
  estimateMs: null,
  issues: [],
  hasMore: false,
  search: () => [],
  stop: () => {},
  continue: () => {},
  retry: () => {},
};
const pendings = new Map<string, FieldNamesView>();
const noSubscribe = () => () => {};
const NO_VIEW: FieldNamesView = { ...PENDING, question: null };
const noView = () => NO_VIEW;

/**
 * The field names of the current range. `active` false reads what is there without asking (the query bar
 * before its first use); true asks if nobody has.
 */
export function useFieldNames(active = true): FieldNamesView {
  // Without a provider (a feature's test mounting a shared piece alone), nothing is asked and no names show.
  const store = useContext(StoreContext);
  useEffect(() => (active && store ? store.need() : undefined), [store, active]);
  const view = useSyncExternalStore(store?.subscribe ?? noSubscribe, store?.get ?? noView, store?.get ?? noView);
  const question = questionKey('fields', fieldNamesRequest(useQuery()));
  if (store && view.question === question) return view;
  // Between a change of range and the store's update, the old names are not shown.
  let p = pendings.get(question);
  if (!p) {
    pendings.clear();
    pendings.set(question, (p = { ...PENDING, question, state: active && store ? { kind: 'loading' } : { kind: 'idle' } }));
  }
  return p;
}

// ---------------------------------------------------------------------------
// Names by term, asked of the plugin

/** Names one search by term may hold. */
export const SEARCH_LIMIT = 1_000;

export interface FieldNameSearch {
  /** The names whose path contains the term, as the plugin matched them; empty while nothing is asked. */
  fields: readonly FieldInfo[];
  state: PartState;
  /** More names contain the term than `SEARCH_LIMIT`. */
  truncated: boolean;
}

const NO_SEARCH: FieldNameSearch = { fields: [], state: { kind: 'idle' }, truncated: false };

/**
 * The names containing `term` in the files of the range, asked of the plugin: for when the shared answer
 * does not hold every name (`truncated`), so that a name it misses can still be found. Asks only while
 * `active` and the term is not empty; a changed term is a new question (the old one is dropped).
 */
export function useFieldNameSearch(term: string, active: boolean): FieldNameSearch {
  const t = term.trim();
  const base = fieldNamesRequest(useQuery());
  const request: FieldsRequest | null = active && t !== '' ? { ...base, term: t, limit: SEARCH_LIMIT } : null;
  const view = useParts(fieldsSpec, request);
  if (!request) return NO_SEARCH;
  return { fields: view.data?.fields ?? [], state: view.state, truncated: view.data?.truncated ?? false };
}
