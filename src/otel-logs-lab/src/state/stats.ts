// One `stats` request per question (design 2.4): the chart's timeline and every opened field's values travel
// in the same request, because each `stats` request opens every file of its part.
//
// Consumers register sections: a timeline (step, origin, by) or the values of one key. Sections registered
// in the same commit are sent together, once the commit's effects have run (a microtask later). A section
// registered while the question's request is still young (sent less than JOIN_MS ago, no answer yet) joins
// it: that request is asked again with the union. Later, a new section gets a request of its own carrying
// only that section ("a field opened later asks `stats` with only its own section"). A request keeps
// running while any of its sections is registered and is aborted when it serves nobody. A request holds at
// most one timeline, so a changed grid or `by` is a timeline-only request.
//
// Every request is a `PartsRunner`: the 20-second rule, busy, failures and the settled cache are unchanged.
// Stop, continue and retry act on the request that serves a section, so they act on every section that
// shares it.

import { createContext, createElement, useContext, useEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { Transport } from '../api/client';
import {
  PartsRunner,
  SettledCache,
  stableStringify,
  statsSpec,
  type Clock,
  type MergedValues,
  type PartState,
  type PartsSnapshot,
  type StatsAcc,
} from '../api/parts';
import { usePartsEnv } from '../api/useParts';
import type { Issue, Query, StatsRequest, TimelineAnswer, TimelineRequest, Window } from '../api/wire';
import { useQuery } from './query';
import { outcomeOf, outcomeStore } from './outcome';

/** A key's merged values when they could be counted. */
export type CountedValues = Extract<MergedValues, { countable: true }>;

/** A section of a `stats` request. */
export type StatsSection = { timeline: TimelineRequest } | { values: string };

/** A section joins a request sent less than this long ago that has no answer yet. */
export const JOIN_MS = 100;
/** Value keys one `stats` request may carry (the plugin's limit); more go to further requests. */
export const MAX_VALUE_KEYS = 32;

export function sectionKey(s: StatsSection): string {
  return 'timeline' in s
    ? JSON.stringify(['t', s.timeline.step, s.timeline.origin, s.timeline.by ?? null])
    : JSON.stringify(['v', s.values]);
}

function sectionOf(key: string): StatsSection {
  const parts = JSON.parse(key) as [string, ...unknown[]];
  if (parts[0] === 'v') return { values: parts[1] as string };
  const [, step, origin, by] = parts as [string, number, number, string | null];
  return { timeline: by === null ? { step, origin } : { step, origin, by } };
}

export function questionKeyOf(q: Query): string {
  return stableStringify(q);
}

/** What a consumer sees of its own section: the shape of `useParts`, with the section's data only. */
export interface SectionView<T> {
  /** The question (`questionKeyOf(query)`) this view belongs to; `null` before any. */
  question: string | null;
  state: PartState;
  data: T | null;
  window: Window | null;
  covered: Window | null;
  coveredFraction: number;
  remaining: PartsSnapshot<unknown>['remaining'];
  estimateMs: number | null;
  usedMs: number;
  parts: number;
  cachedParts: number;
  issues: Issue[];
  searched: string[];
  settledBefore: number | null;
  hasMore: boolean;
  /** The sections of the request serving this one (they stop and continue together). */
  sharedWith: string[];
  stop(): void;
  continue(): void;
  retry(): void;
}

const noop = () => {};

function pendingView<T>(question: string | null): SectionView<T> {
  return {
    question,
    state: question === null ? { kind: 'idle' } : { kind: 'loading' },
    data: null,
    window: null,
    covered: null,
    coveredFraction: 0,
    remaining: null,
    estimateMs: null,
    usedMs: 0,
    parts: 0,
    cachedParts: 0,
    issues: [],
    searched: [],
    settledBefore: null,
    hasMore: false,
    sharedWith: [],
    stop: noop,
    continue: noop,
    retry: noop,
  };
}

interface Group {
  sections: string[];
  timeline: string | null;
  runner: PartsRunner<'stats', StatsAcc>;
  sentAt: number;
  unsubscribe: () => void;
}

export interface CoordinatorOptions {
  transport: Transport;
  cache?: SettledCache;
  clock?: Clock;
  /** Scheduling of the flush after registrations; tests may pass their own. */
  schedule?: (fn: () => void) => void;
  /** Publish outcomes to `state/outcome.ts` (the page's coordinator does; tests may turn it off). */
  publishOutcome?: boolean;
}

export class StatsCoordinator {
  private query: Query | null = null;
  private question: string | null = null;
  private registered = new Map<string, number>();
  private groups: Group[] = [];
  private scheduled = false;
  private listeners = new Set<() => void>();
  private views = new Map<string, { snap: PartsSnapshot<StatsAcc> | null; group: Group | null; question: string | null; view: SectionView<unknown> }>();
  private readonly now: () => number;
  private readonly schedule: (fn: () => void) => void;
  private readonly publishes: boolean;

  constructor(private readonly opts: CoordinatorOptions) {
    this.publishes = opts.publishOutcome ?? true;
    this.now = opts.clock ? () => opts.clock!.now() : () => performance.now();
    // Wrapped: a browser refuses `queueMicrotask` called as a method of another object.
    this.schedule = opts.schedule ?? ((fn) => queueMicrotask(fn));
  }

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  /** The question all sections are about; a change starts a new shared request. */
  setQuery(q: Query): void {
    const key = questionKeyOf(q);
    if (key === this.question) return;
    this.query = q;
    this.question = key;
    for (const g of this.groups) this.drop(g);
    this.groups = [];
    this.requestFlush();
  }

  /** Registers a section for the current question; returns its unregistration. */
  register(section: StatsSection): () => void {
    const key = sectionKey(section);
    this.registered.set(key, (this.registered.get(key) ?? 0) + 1);
    this.requestFlush();
    let done = false;
    return () => {
      if (done) return;
      done = true;
      const n = (this.registered.get(key) ?? 1) - 1;
      if (n <= 0) this.registered.delete(key);
      else this.registered.set(key, n);
      this.requestFlush();
    };
  }

  /** The view of a section (stable between changes). */
  view<T>(section: StatsSection | string): SectionView<T> {
    const key = typeof section === 'string' ? section : sectionKey(section);
    const group = this.groups.find((g) => g.sections.includes(key)) ?? null;
    const snap = group ? group.runner.getSnapshot() : null;
    const cached = this.views.get(key);
    if (cached && cached.snap === snap && cached.group === group && cached.question === this.question)
      return cached.view as SectionView<T>;
    const view = group && snap ? this.makeView(key, group, snap) : pendingView(this.registered.has(key) ? this.question : null);
    this.views.set(key, { snap, group, question: this.question, view });
    return view as SectionView<T>;
  }

  /** The sections of each request in flight or done, for diagnostics and tests. */
  requests(): string[][] {
    return this.groups.map((g) => g.sections.slice());
  }

  /** Aborts everything; registrations stay (their owners remove them). */
  dispose(): void {
    for (const g of this.groups) this.drop(g);
    this.groups = [];
    this.query = null;
    this.question = null;
    this.emit();
  }

  /**
   * The counted values of a key that some consumer has open, or `null`: read-only, it registers nothing
   * (the query bar's completion offers them).
   */
  countedValues(key: string): CountedValues | null {
    const k = sectionKey({ values: key });
    if (!this.registered.has(k)) return null;
    const data = this.view<MergedValues>(k).data;
    return data && data.countable ? data : null;
  }

  // -- internals --

  private requestFlush(): void {
    if (this.scheduled) return;
    this.scheduled = true;
    this.schedule(() => {
      this.scheduled = false;
      this.flush();
    });
  }

  private flush(): void {
    if (!this.query) return this.emit();
    // A request serving nobody any more is aborted.
    for (const g of this.groups.filter((g) => !g.sections.some((s) => this.registered.has(s)))) this.drop(g);
    this.groups = this.groups.filter((g) => g.sections.some((s) => this.registered.has(s)));

    const served = new Set(this.groups.flatMap((g) => g.sections));
    const waiting = [...this.registered.keys()].filter((k) => !served.has(k)).sort();
    if (waiting.length > 0) this.assign(waiting);
    this.emit();
  }

  private assign(waiting: string[]): void {
    const timelines = waiting.filter((k) => 'timeline' in sectionOf(k));
    const values = waiting.filter((k) => 'values' in sectionOf(k));

    // Young requests: sent moments ago, no answer yet. New sections join one by asking it again.
    const young = this.groups.find((g) => this.now() - g.sentAt < JOIN_MS && g.runner.getSnapshot().parts === 0);
    if (young) {
      const joinTimeline = young.timeline === null ? timelines.shift() : undefined;
      const room = MAX_VALUE_KEYS - young.sections.filter((s) => 'values' in sectionOf(s)).length;
      if (joinTimeline !== undefined || (values.length > 0 && room > 0)) {
        const sections = [...young.sections, ...(joinTimeline !== undefined ? [joinTimeline] : []), ...values.splice(0, Math.max(0, room))];
        young.sections = sections;
        young.timeline = young.timeline ?? joinTimeline ?? null;
        young.runner.ask(this.requestOf(sections));
      }
    }

    // The first request of a question carries one timeline and every values section; later ones carry only
    // what was added.
    while (timelines.length > 0 || values.length > 0) {
      this.start([...(timelines.length > 0 ? [timelines.shift()!] : []), ...values.splice(0, MAX_VALUE_KEYS)]);
    }
  }

  private start(sections: string[]): void {
    const runner = new PartsRunner(statsSpec, {
      transport: this.opts.transport,
      ...(this.opts.cache ? { cache: this.opts.cache } : {}),
      ...(this.opts.clock ? { clock: this.opts.clock } : {}),
    });
    const group: Group = {
      sections,
      timeline: sections.find((s) => 'timeline' in sectionOf(s)) ?? null,
      runner,
      sentAt: this.now(),
      unsubscribe: runner.subscribe(() => this.emit()),
    };
    this.groups.push(group);
    runner.ask(this.requestOf(sections));
  }

  private requestOf(sections: string[]): StatsRequest {
    const req: StatsRequest = { op: 'stats', query: this.query! };
    const keys: string[] = [];
    for (const s of sections) {
      const sec = sectionOf(s);
      if ('timeline' in sec) req.timeline = sec.timeline;
      else keys.push(sec.values);
    }
    if (keys.length > 0) req.values = keys.sort().map((key) => ({ key }));
    return req;
  }

  private drop(g: Group): void {
    g.unsubscribe();
    g.runner.dispose();
  }

  private makeView(key: string, group: Group, snap: PartsSnapshot<StatsAcc>): SectionView<unknown> {
    const section = sectionOf(key);
    const data: TimelineAnswer | MergedValues | null = !snap.data
      ? null
      : 'timeline' in section
        ? snap.data.timeline
        : (snap.data.values.find((v) => v.key === section.values) ?? null);
    const runner = group.runner;
    return {
      question: this.question,
      state: snap.state,
      data,
      window: snap.window,
      covered: snap.covered,
      coveredFraction: snap.coveredFraction,
      remaining: snap.remaining,
      estimateMs: snap.estimateMs,
      usedMs: snap.usedMs,
      parts: snap.parts,
      cachedParts: snap.cachedParts,
      issues: snap.issues,
      searched: snap.searched,
      settledBefore: snap.settledBefore,
      hasMore: snap.hasMore,
      sharedWith: group.sections.slice(),
      stop: () => runner.stop(),
      continue: () => runner.continue(),
      retry: () => runner.retry(),
    };
  }

  private emit(): void {
    this.publishOutcome();
    for (const l of [...this.listeners]) l();
  }

  /** What the statistics' answers say about the query, for the query bar (`state/outcome.ts`). */
  private publishOutcome(): void {
    if (!this.publishes) return;
    if (!this.query) return outcomeStore.publish(OUTCOME_SOURCE, null);
    const searched = new Set<string>();
    let refused: ReturnType<typeof outcomeOf>['refusal'] = null;
    for (const g of this.groups) {
      const snap = g.runner.getSnapshot();
      const o = outcomeOf(this.query, snap);
      for (const s of o.searched) searched.add(s);
      refused ??= o.refusal;
    }
    outcomeStore.publish(OUTCOME_SOURCE, { query: this.query, searched: [...searched].sort(), refusal: refused });
  }
}

const OUTCOME_SOURCE = 'stats';

// ---------------------------------------------------------------------------
// React

const CoordinatorContext = createContext<StatsCoordinator | null>(null);

/** One coordinator per page environment; it follows the current question. */
export function StatsProvider({ children }: { children: ReactNode }) {
  const env = usePartsEnv();
  const [coordinator] = useState(
    () => new StatsCoordinator({ transport: env.transport, cache: env.cache, ...(env.clock ? { clock: env.clock } : {}) }),
  );
  const query = useQuery();
  // Runs after the children's registrations in the same commit, so they travel in one request.
  useEffect(() => coordinator.setQuery(query), [coordinator, query]);
  useEffect(() => () => coordinator.dispose(), [coordinator]);
  return createElement(CoordinatorContext.Provider, { value: coordinator }, children);
}

function useCoordinator(): StatsCoordinator {
  const c = useContext(CoordinatorContext);
  if (!c) throw new Error('stats sections need a StatsProvider above them');
  return c;
}

function useSection<T>(section: StatsSection | null): SectionView<T> {
  const c = useCoordinator();
  const key = section ? sectionKey(section) : null;
  const question = questionKeyOf(useQuery());
  useEffect(() => (key ? c.register(sectionOf(key)) : undefined), [c, key]);
  const view = useSyncExternalStore(
    c.subscribe,
    () => (key ? c.view<T>(key) : IDLE),
    () => (key ? c.view<T>(key) : IDLE),
  ) as SectionView<T>;
  // Between a change of question and the coordinator's next flush, the view still shows the old question.
  if (key === null) return view;
  return view.question === question ? view : (pendingFor(question) as SectionView<T>);
}

const IDLE = pendingView<never>(null);
const pendings = new Map<string, SectionView<never>>();

function pendingFor(question: string): SectionView<never> {
  let v = pendings.get(question);
  if (!v) {
    pendings.clear();
    pendings.set(question, (v = pendingView(question)));
  }
  return v;
}

/** The chart's (or the services view's) timeline; `null` asks nothing. */
export function useStatsTimeline(timeline: TimelineRequest | null): SectionView<TimelineAnswer> {
  const t = timeline ? { step: timeline.step, origin: timeline.origin, ...(timeline.by !== undefined ? { by: timeline.by } : {}) } : null;
  return useSection<TimelineAnswer>(t ? { timeline: t } : null);
}

/**
 * The counted values of a key when some consumer has the field open, else `null`. Registers nothing, so it
 * never causes a request.
 */
export function useCountedValues(key: string | null): CountedValues | null {
  const c = useCoordinator();
  const question = questionKeyOf(useQuery());
  const read = () => (key && c.view(sectionKey({ values: key })).question === question ? c.countedValues(key) : null);
  return useSyncExternalStore(c.subscribe, read, read);
}

/** The values of one field; `null` asks nothing. */
export function useStatsValues(key: string | null): SectionView<MergedValues> {
  return useSection<MergedValues>(key === null ? null : { values: key });
}
