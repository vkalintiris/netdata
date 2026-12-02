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
//
// Three additions follow the same rules:
// - A section may add conditions to the page's (`also`, the services view's chart of one service): such
//   sections share requests only with sections of the same extra conditions. The extra conditions are
//   combined with the page's by family (`combineConditions`), because the plugin refuses two conditions of
//   one family on one key; a combination that matches nothing is answered here, with zero, and one that
//   cannot be made fails the section with words (and throws in development, where the section is made).
// - The question's total (`useQuestionTotal`) registers a hidden section. It rides on a registered
//   timeline when there is one; otherwise it is a timeline of few buckets in the page's request. It never
//   shows in `sharedWith`.
// - Live mode refreshes the head of the timelines (`refreshHead`): the buckets it overlaps are replaced,
//   buckets that left the sliding range are dropped whole, and values are not asked again.
// - A values section may be counted again over another window (`refreshValues`, the fields panel's
//   "Refresh counts" while live): its own request; the question and every other section stay as they are.
// - With free text in the question, the list goes first: the list's search and the counts would scan the
//   same files at once, and the rows a user looks for would come about twice as late. While a list is
//   mounted, no request of such a question is sent until the list's search rests (`listRested`); the views
//   say `afterList` meanwhile. Without free text, or without a list (the services view), nothing waits.

import { createContext, createElement, useContext, useEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import { ApiError, type Transport } from '../api/client';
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
import { dropBefore, replaceFrom } from '../api/parts';
import { usePartsEnv } from '../api/useParts';
import type { Condition, Issue, Query, Seconds, StatsAnswer, StatsRequest, TimelineAnswer, TimelineRequest, Window } from '../api/wire';
import { encodeCondition } from './address';
import { combineConditions, useQuery, type Combination } from './query';
import { addressStore } from './store';
import { outcomeOf, outcomeStore, type Outcome } from './outcome';

/** A key's merged values when they could be counted. */
export type CountedValues = Extract<MergedValues, { countable: true }>;

/**
 * A section of a `stats` request. `also`: conditions added to the page's for this section only (a chart of
 * one service); such sections travel only with sections of the same extra conditions.
 */
export type StatsSection = ({ timeline: TimelineRequest } | { values: string }) & { also?: Condition[] };

/** The hidden section of the question's total (`useQuestionTotal`). */
const TOTAL = JSON.stringify(['T']);
/** Its key, for `registerKey` outside the hooks; features use `useQuestionTotal` or `useReadQuestionTotal`. */
export const TOTAL_SECTION_KEY = TOTAL;
/** The total's own timeline, when no timeline is registered: few buckets over the window. */
const TOTAL_BUCKETS = 48;

/** A section joins a request sent less than this long ago that has no answer yet. */
export const JOIN_MS = 100;
/** Value keys one `stats` request may carry (the plugin's limit); more go to further requests. */
export const MAX_VALUE_KEYS = 32;

const alsoKey = (also: Condition[] | undefined) => (also && also.length > 0 ? also.map(encodeCondition).join('&') : '');

export function sectionKey(s: StatsSection): string {
  const also = alsoKey(s.also);
  const key: unknown[] = 'timeline' in s ? ['t', s.timeline.step, s.timeline.origin, s.timeline.by ?? null] : ['v', s.values];
  if (also !== '') key.push(also);
  return JSON.stringify(key);
}

/** The extra conditions' key of a section key (`''` for none). */
function alsoOfKey(key: string): string {
  if (key === TOTAL) return '';
  const parts = JSON.parse(key) as unknown[];
  const last = parts[parts[0] === 'v' ? 2 : 4];
  return typeof last === 'string' ? last : '';
}

const isTimelineKey = (key: string) => key === TOTAL || (JSON.parse(key) as unknown[])[0] === 't';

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
  /** Live: when the head was last replaced (page clock, ms) and the state of the head request; else `null`. */
  head: { at: number | null; state: PartState } | null;
  /** The question has free text and its counts wait until the list's search rests. */
  afterList: boolean;
  /**
   * Values counted again (`refreshValues`): the window asked, when that count completed (page clock, ms;
   * `null` while it runs) and its state; else `null`. Until it completes the view shows the earlier counts;
   * then `data`, `window`, `covered`, `issues` and `state` are the new count's.
   */
  refresh: { window: Window; at: number | null; state: PartState } | null;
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
    afterList: false,
    head: null,
    refresh: null,
    stop: noop,
    continue: noop,
    retry: noop,
  };
}

interface Group {
  sections: string[];
  timeline: string | null;
  /** The extra conditions of every section of the group (`''` for none). */
  also: string;
  /** The question's query with the extra conditions combined in, and who answers it (`baseOf`). */
  query: Query;
  transport: Transport;
  /** The extra conditions cannot be combined with the page's: nothing to refresh. */
  clash: boolean;
  runner: PartsRunner<'stats', StatsAcc>;
  sentAt: number;
  unsubscribe: () => void;
  /** Live: the newest head request, in flight or settled. */
  head: Head | null;
  /** Live: the replaced head and the sliding window, once a head request completed. */
  slide: { from: number; overlay: TimelineAnswer; window: Window; at: number } | null;
}

interface Head {
  runner: PartsRunner<'stats', StatsAcc>;
  from: number;
  to: number;
  range: number;
  unsubscribe: () => void;
  /** Answered, failed for good, stopped by the 20-second rule, or dropped: a next head may be asked. */
  settled: boolean;
  /** Resolves with the request's server time once `settled`, and its count when it was answered whole. */
  done: Promise<HeadDone>;
  settle: (d: HeadDone) => void;
}

interface HeadDone {
  usedMs: number;
  /** The matches of the page's own question over the head, when a head without extra conditions completed. */
  matched: HeadCount | null;
}

/** The matches the head counted over `[from, to)`: live's rate is `records / (to − from)`. */
export interface HeadCount {
  records: number;
  from: Seconds;
  to: Seconds;
}

/** What `refreshHead` did. */
export interface HeadRefresh {
  /** A head request of an earlier call is still in flight: nothing was asked, and nothing was aborted. */
  skipped: boolean;
  /**
   * Settles when the head requests in flight after this call settle (answered, failed for good, or dropped by
   * a changed question), with the longest server time among them; at once when nothing is in flight.
   * `matched`: what the head of the page's own question counted, when it was answered whole (live's rate).
   */
  settled: Promise<{ usedMs: number; matched: HeadCount | null }>;
}

/** Values sections counted again over `window` (`refreshValues`): one request for the keys of one call. */
interface Refresh {
  /** Section keys it still serves; a newer refresh of a key takes it over. */
  sections: string[];
  window: Window;
  runner: PartsRunner<'stats', StatsAcc>;
  unsubscribe: () => void;
  /** When it completed (page clock, ms). */
  at: number | null;
}

/** What `useQuestionTotal` gives: the matches of the current question and how far the count got. */
export interface QuestionTotal {
  question: string | null;
  state: PartState;
  /** `null` until a first part arrived. */
  total: number | null;
  /** The range the total covers (moves forward in live mode). */
  window: Window | null;
  covered: Window | null;
  /** The count covers the whole window (complete or incomplete). */
  done: boolean;
  /**
   * The issues of the answers the total comes from (why it is incomplete), without `uncounted`: records a
   * breakdown could not count are still in the total.
   */
  issues: Issue[];
  /** The count waits until the list's search rests (free text in the question). */
  afterList: boolean;
}

const NO_ISSUES: Issue[] = [];
const pendingTotals = new Map<string, QuestionTotal>();

/** The total before anything is counted: one object per question (and whether it waits for the list). */
function pendingTotal(question: string | null, afterList = false): QuestionTotal {
  const k = JSON.stringify([question, afterList]);
  let t = pendingTotals.get(k);
  if (!t) {
    if (pendingTotals.size > 16) pendingTotals.clear();
    t = { question, state: { kind: question ? 'loading' : 'idle' }, total: null, window: null, covered: null, done: false, issues: NO_ISSUES, afterList };
    pendingTotals.set(k, t);
  }
  return t;
}

/**
 * The list's search rests: a full page or the end (complete, incomplete), a pause (the 20-second rule, or
 * stopped), or a failure. Loading, counting on and busy do not.
 */
export function searchRests(state: PartState): boolean {
  switch (state.kind) {
    case 'complete':
    case 'incomplete':
    case 'failed':
      return true;
    case 'counting':
      return state.waiting !== null;
    default:
      return false;
  }
}

export interface CoordinatorOptions {
  transport: Transport;
  cache?: SettledCache;
  clock?: Clock;
  /** Scheduling of the flush after registrations; tests may pass their own. */
  schedule?: (fn: () => void) => void;
  /** Publish outcomes to `state/outcome.ts` (the page's coordinator does; tests may turn it off). */
  publishOutcome?: boolean;
  /** The page's clock in ms, for `head.at` (the address store's `now()` by default). */
  pageNow?: () => number;
}

export class StatsCoordinator {
  private query: Query | null = null;
  private question: string | null = null;
  private registered = new Map<string, number>();
  private groups: Group[] = [];
  private scheduled = false;
  private listeners = new Set<() => void>();
  private views = new Map<
    string,
    {
      snap: PartsSnapshot<StatsAcc> | null;
      group: Group | null;
      question: string | null;
      view: SectionView<unknown>;
      headSnap: PartsSnapshot<StatsAcc> | null;
      slide: Group['slide'];
      refresh: Refresh | null;
      refreshSnap: PartsSnapshot<StatsAcc> | null;
      refreshAt: number | null;
      held: boolean;
      registered: boolean;
    }
  >();
  /** Lists mounted now (`listMounted`); with none, nothing waits for a list. */
  private lists = 0;
  /** The question whose list search has rested (`listRested`). */
  private rested: string | null = null;
  private refreshes: Refresh[] = [];
  /** Live: the range the last `refreshHead` slid to, `[to − rangeSeconds, to)`; `null` before. */
  private slid: Window | null = null;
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
    // Head requests in flight and slid windows belong to the old question: dropped with their groups.
    this.query = q;
    this.question = key;
    for (const g of this.groups) this.drop(g);
    this.groups = [];
    this.dropRefreshes();
    this.slid = null;
    this.requestFlush();
  }

  /** Registers a section for the current question; returns its unregistration. */
  register(section: StatsSection): () => void {
    this.noteAlso(section.also);
    return this.registerKey(sectionKey(section));
  }

  /** Registers by key (the hidden total section). */
  registerKey(key: string): () => void {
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
    const headSnap = group?.head ? group.head.runner.getSnapshot() : null;
    const slide = group?.slide ?? null;
    const refresh = this.refreshOf(key);
    const refreshSnap = refresh ? refresh.runner.getSnapshot() : null;
    const refreshAt = refresh?.at ?? null;
    const held = this.held();
    // A view read before its section registered says no question; registering must not keep that one.
    const registered = this.registered.has(key);
    const cached = this.views.get(key);
    if (
      cached &&
      cached.snap === snap &&
      cached.group === group &&
      cached.question === this.question &&
      cached.headSnap === headSnap &&
      cached.slide === slide &&
      cached.refresh === refresh &&
      cached.refreshSnap === refreshSnap &&
      cached.refreshAt === refreshAt &&
      cached.held === held &&
      cached.registered === registered
    )
      return cached.view as SectionView<T>;
    let view: SectionView<unknown>;
    if (group && snap) view = this.makeView(key, group, snap, refresh);
    else {
      const question = registered ? this.question : null;
      view = question !== null && held ? { ...pendingView(question), afterList: true } : pendingView(question);
    }
    this.views.set(key, { snap, group, question: this.question, view, headSnap, slide, refresh, refreshSnap, refreshAt, held, registered });
    return view as SectionView<T>;
  }

  /** The sections of each request in flight or done, for diagnostics and tests. */
  requests(): string[][] {
    return this.groups.map((g) => g.sections.slice());
  }

  /** A list is on the page (its counts may wait for it); returns the removal. */
  listMounted(): () => void {
    this.lists++;
    this.requestFlush();
    let done = false;
    return () => {
      if (done) return;
      done = true;
      this.lists--;
      this.requestFlush();
    };
  }

  /** The list's search for `question` (`questionKeyOf`) rests: the counts of that question may start. */
  listRested(question: string): void {
    if (this.rested === question) return;
    this.rested = question;
    if (question === this.question) this.requestFlush();
  }

  /** The current question's counts wait for the list (free text, a list mounted, its search not at rest). */
  held(): boolean {
    return !!this.query?.text?.value && this.lists > 0 && this.rested !== this.question;
  }

  /**
   * Live: asks every timeline again over `[from, to)` with its own conditions (the question's, and a section's
   * extra ones combined in), `from` moved down to the
   * start of its bucket. When that request completes, the buckets at or after `from` are replaced by its
   * answer's, buckets that end at or before `to − rangeSeconds` are dropped whole, and the timeline's window
   * becomes the range its total covers. Values are not asked (they are frozen while live). A busy or failed
   * head request keeps the old buckets; a change of question drops it.
   *
   * While any head request is still in flight the call is skipped (`skipped`), never aborting it: on an
   * agent slower than live's pace, aborting would leave the counts standing still. The caller paces itself
   * on `settled` and asks again over the range it could not ask for.
   */
  refreshHead(from: Seconds, to: Seconds, rangeSeconds: Seconds): HeadRefresh {
    const pending: Promise<HeadDone>[] = [];
    for (const g of this.groups) if (g.head && !g.head.settled) pending.push(g.head.done);
    if (pending.length > 0) return { skipped: true, settled: longest(pending) };
    if (!this.query || this.held()) return { skipped: false, settled: longest([]) };
    this.slid = { after: to - rangeSeconds, before: to };
    for (const g of this.groups) {
      if (g.timeline === null || g.clash) continue;
      const tl = this.timelineOf(g.timeline);
      const aligned = tl.origin + Math.floor((from - tl.origin) / tl.step) * tl.step;
      this.dropHead(g);
      const runner = new PartsRunner(statsSpec, { transport: g.transport, ...(this.opts.clock ? { clock: this.opts.clock } : {}) });
      let settle: (d: HeadDone) => void = () => {};
      const done = new Promise<HeadDone>((r) => (settle = r));
      const head: Head = { runner, from: aligned, to, range: rangeSeconds, unsubscribe: () => {}, settled: false, done, settle };
      head.unsubscribe = runner.subscribe(() => this.onHead(g, head));
      g.head = head;
      pending.push(done);
      runner.ask({ op: 'stats', query: { ...g.query, after: aligned, before: to }, timeline: tl });
    }
    this.emit();
    return { skipped: false, settled: longest(pending) };
  }

  /**
   * Counts the values of registered `keys` again over `window`: by default the range live mode slid to
   * (`[to − rangeSeconds, to)` of the last `refreshHead`), else the question's window. One request for the
   * keys of one call, under the question's conditions; the question, the timelines and every other section
   * are not touched. Each section keeps its counts until that request completes, then shows the new ones
   * with `window` set to the window asked (`SectionView.refresh` says so). A newer refresh of a key replaces
   * the older; a change of question, or the section's unregistration, drops it. Keys not registered are
   * ignored.
   */
  refreshValues(keys: string | readonly string[], window?: Window): void {
    const q = this.query;
    if (!q || this.held()) return;
    const w = window ?? this.slid ?? { after: q.after, before: q.before };
    const sections: string[] = [];
    for (const k of typeof keys === 'string' ? [keys] : keys) {
      const sk = sectionKey({ values: k });
      if (this.registered.has(sk) && !sections.includes(sk)) sections.push(sk);
    }
    if (sections.length === 0 || w.after >= w.before) return;
    for (const r of this.refreshes) r.sections = r.sections.filter((sk) => !sections.includes(sk));
    this.pruneRefreshes();
    const runner = new PartsRunner(statsSpec, { transport: this.opts.transport, ...(this.opts.clock ? { clock: this.opts.clock } : {}) });
    const refresh: Refresh = { sections, window: { ...w }, runner, unsubscribe: () => {}, at: null };
    refresh.unsubscribe = runner.subscribe(() => this.onRefresh(refresh));
    this.refreshes.push(refresh);
    const values: { key: string }[] = [];
    for (const sk of sections) values.push({ key: (sectionOf(sk) as { values: string }).values });
    values.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
    runner.ask({ op: 'stats', query: { ...q, after: w.after, before: w.before }, values });
    this.emit();
  }

  /**
   * The question's total, from a registered timeline when there is one, else from the hidden section. The
   * same object is returned until the view it comes from changes, so that it can be
   * a `useSyncExternalStore` snapshot.
   */
  total(): QuestionTotal {
    const key = this.totalKey();
    const view = key ? this.view<TimelineAnswer>(key) : null;
    const held = this.held();
    const c = this.totalCache;
    if (c && c.view === view && c.question === this.question && c.held === held) return c.total;
    let total: QuestionTotal;
    if (!view || view.question === null) total = pendingTotal(this.question, held && view !== null);
    else {
      const done = view.state.kind === 'complete' || view.state.kind === 'incomplete';
      const sum = view.data && (view.parts > 0 || view.head?.at) ? view.data.buckets.reduce((n, b) => n + b.count, 0) : null;
      // Records the breakdown could not count are still counted: they leave the total exact.
      const issues = view.issues.filter((i) => i.kind !== 'uncounted');
      const state = issues.length === view.issues.length ? view.state : sectionState(view.state, issues);
      total = { question: view.question, state, total: sum, window: view.window, covered: view.covered, done, issues, afterList: view.afterList };
    }
    this.totalCache = { view, question: this.question, total, held };
    return total;
  }

  private totalCache: { view: SectionView<TimelineAnswer> | null; question: string | null; total: QuestionTotal; held: boolean } | null = null;

  /** `total()` bound, for `useSyncExternalStore`. */
  totalSnapshot = (): QuestionTotal => this.total();

  /** Aborts everything; registrations stay (their owners remove them). */
  dispose(): void {
    for (const g of this.groups) this.drop(g);
    this.groups = [];
    this.dropRefreshes();
    this.slid = null;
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

  /** The registered timeline the total rides on, else the hidden total section if registered. */
  private totalKey(): string | null {
    if (!this.registered.has(TOTAL)) return null;
    const visible = [...this.registered.keys()].find((k) => k !== TOTAL && isTimelineKey(k) && alsoOfKey(k) === '');
    return visible ?? TOTAL;
  }

  private flush(): void {
    if (!this.query) return this.emit();
    // The total needs no request of its own while a timeline of the page's question is registered.
    const needed = (k: string) => this.registered.has(k) && (k !== TOTAL || this.totalKey() === TOTAL);
    // A request serving nobody any more is aborted.
    for (const g of this.groups.filter((g) => !g.sections.some(needed))) this.drop(g);
    this.groups = this.groups.filter((g) => g.sections.some(needed));
    for (const r of this.refreshes) r.sections = r.sections.filter((sk) => this.registered.has(sk));
    this.pruneRefreshes();
    if (this.held()) return this.emit();

    const served = new Set(this.groups.flatMap((g) => g.sections));
    const waiting = [...this.registered.keys()].filter((k) => needed(k) && !served.has(k)).sort();
    // Sections with the same extra conditions travel together.
    const byAlso = new Map<string, string[]>();
    for (const k of waiting) {
      const a = alsoOfKey(k);
      byAlso.set(a, [...(byAlso.get(a) ?? []), k]);
    }
    for (const [also, keys] of byAlso) this.assign(keys, also);
    this.emit();
  }

  private assign(waiting: string[], also: string): void {
    const timelines = waiting.filter(isTimelineKey);
    const values = waiting.filter((k) => !isTimelineKey(k));

    // Young requests: sent moments ago, no answer yet. New sections join one by asking it again.
    const young = this.groups.find((g) => g.also === also && this.now() - g.sentAt < JOIN_MS && g.runner.getSnapshot().parts === 0);
    if (young) {
      const joinTimeline = young.timeline === null ? timelines.shift() : undefined;
      const room = MAX_VALUE_KEYS - young.sections.filter((s) => !isTimelineKey(s)).length;
      if (joinTimeline !== undefined || (values.length > 0 && room > 0)) {
        const sections = [...young.sections, ...(joinTimeline !== undefined ? [joinTimeline] : []), ...values.splice(0, Math.max(0, room))];
        young.sections = sections;
        young.timeline = young.timeline ?? joinTimeline ?? null;
        young.runner.ask(this.requestOf(young.query, sections));
      }
    }

    // The first request of a question carries one timeline and every values section; later ones carry only
    // what was added.
    while (timelines.length > 0 || values.length > 0) {
      this.start([...(timelines.length > 0 ? [timelines.shift()!] : []), ...values.splice(0, MAX_VALUE_KEYS)], also);
    }
  }

  private start(sections: string[], also: string): void {
    const base = this.baseOf(also);
    const runner = new PartsRunner(statsSpec, {
      transport: base.transport,
      ...(this.opts.cache && base.transport === this.opts.transport ? { cache: this.opts.cache } : {}),
      ...(this.opts.clock ? { clock: this.opts.clock } : {}),
    });
    const group: Group = {
      sections,
      timeline: sections.find(isTimelineKey) ?? null,
      also,
      query: base.query,
      transport: base.transport,
      clash: base.clash,
      runner,
      sentAt: this.now(),
      unsubscribe: runner.subscribe(() => this.emit()),
      head: null,
      slide: null,
    };
    this.groups.push(group);
    runner.ask(this.requestOf(group.query, sections));
  }

  /**
   * The query a group of extra conditions asks, and who answers it: the plugin, or this page when the
   * combination matches nothing (zero) or cannot be made (a failure in words).
   */
  private baseOf(also: string): { query: Query; transport: Transport; clash: boolean } {
    const q = this.query!;
    const extra = also === '' ? [] : (this.alsoOf.get(also) ?? []);
    if (extra.length === 0) return { query: q, transport: this.opts.transport, clash: false };
    const combined = combineConditions(q.where, extra);
    if (combined.kind === 'where') return { query: { ...q, where: combined.where }, transport: this.opts.transport, clash: false };
    return { query: q, transport: combined.kind === 'nothing' ? NOTHING_TRANSPORT : clashTransport(combined), clash: combined.kind === 'clash' };
  }

  /** The timeline a timeline section asks; the total's own is a few buckets over the window. */
  private timelineOf(key: string): TimelineRequest {
    if (key !== TOTAL) return (sectionOf(key) as { timeline: TimelineRequest }).timeline;
    const q = this.query!;
    return { step: Math.max(1, Math.ceil((q.before - q.after) / TOTAL_BUCKETS)), origin: q.after };
  }

  private requestOf(query: Query, sections: string[]): StatsRequest {
    const req: StatsRequest = { op: 'stats', query };
    const keys: string[] = [];
    for (const s of sections) {
      if (isTimelineKey(s)) req.timeline = this.timelineOf(s);
      else keys.push((sectionOf(s) as { values: string }).values);
    }
    if (keys.length > 0) req.values = keys.sort().map((key) => ({ key }));
    return req;
  }

  private alsoOf = new Map<string, Condition[]>();

  /** Remembers the conditions of an `also` key (the key alone is their encoding). */
  noteAlso(also: Condition[] | undefined): void {
    const k = alsoKey(also);
    if (k !== '') this.alsoOf.set(k, also!);
  }

  private drop(g: Group): void {
    g.unsubscribe();
    g.runner.dispose();
    this.dropHead(g);
  }

  private dropHead(g: Group): void {
    const head = g.head;
    if (!head) return;
    head.unsubscribe();
    if (!head.settled) {
      head.settled = true;
      head.settle({ usedMs: head.runner.getSnapshot().usedMs, matched: null });
    }
    head.runner.dispose();
    g.head = null;
  }

  private refreshOf(key: string): Refresh | null {
    for (let i = this.refreshes.length - 1; i >= 0; i--) if (this.refreshes[i]!.sections.includes(key)) return this.refreshes[i]!;
    return null;
  }

  /** Aborts the refreshes that serve no section any more. */
  private pruneRefreshes(): void {
    const kept: Refresh[] = [];
    for (const r of this.refreshes) {
      if (r.sections.length > 0) kept.push(r);
      else {
        r.unsubscribe();
        r.runner.dispose();
      }
    }
    this.refreshes = kept;
  }

  private dropRefreshes(): void {
    for (const r of this.refreshes) r.sections = [];
    this.pruneRefreshes();
  }

  private onRefresh(r: Refresh): void {
    if (!this.refreshes.includes(r)) return;
    const snap = r.runner.getSnapshot();
    if (r.at === null && !snap.hasMore && (snap.state.kind === 'complete' || snap.state.kind === 'incomplete')) r.at = this.pageNow();
    this.emit();
  }

  private pageNow(): number {
    return this.opts.pageNow ? this.opts.pageNow() : addressStore().now();
  }

  /** A head request changed: when it is done, its buckets replace the head and the window slides. */
  private onHead(g: Group, head: Head): void {
    if (g.head !== head) return;
    const snap = head.runner.getSnapshot();
    const done = !snap.hasMore && (snap.state.kind === 'complete' || snap.state.kind === 'incomplete');
    const st = snap.state;
    const over = done || (st.kind === 'failed' && st.retryAt === null) || (st.kind === 'counting' && st.waiting !== null);
    if (over && !head.settled) {
      head.settled = true;
      let matched: HeadCount | null = null;
      if (done && g.also === '' && snap.data?.timeline) {
        let records = 0;
        for (const b of snap.data.timeline.buckets) records += b.count;
        matched = { records, from: head.from, to: head.to };
      }
      head.settle({ usedMs: snap.usedMs, matched });
    }
    if (done && snap.data?.timeline) {
      const prev = g.slide;
      const overlay = prev ? replaceFrom(prev.overlay, snap.data.timeline, head.from) : snap.data.timeline;
      g.slide = {
        from: prev ? Math.min(prev.from, head.from) : head.from,
        overlay,
        window: { after: head.to - head.range, before: head.to },
        at: this.pageNow(),
      };
    }
    this.emit();
  }

  private makeView(key: string, group: Group, snap: PartsSnapshot<StatsAcc>, refresh: Refresh | null): SectionView<unknown> {
    const timeline = isTimelineKey(key);
    if (refresh && !timeline) {
      const rsnap = refresh.runner.getSnapshot();
      const runner = refresh.runner;
      const info = { window: refresh.window, at: refresh.at, state: rsnap.state };
      // Until the new count completes, the earlier counts stay; stop, continue and retry act on the new one.
      const base = refresh.at !== null ? this.makeView(key, { ...group, sections: refresh.sections, runner }, rsnap, null) : this.makeView(key, group, snap, null);
      return {
        ...base,
        ...(refresh.at !== null ? { window: refresh.window } : {}),
        refresh: info,
        stop: () => runner.stop(),
        continue: () => runner.continue(),
        retry: () => runner.retry(),
      };
    }
    let data: TimelineAnswer | MergedValues | null = !snap.data
      ? null
      : timeline
        ? snap.data.timeline
        : (snap.data.values.find((v) => v.key === (sectionOf(key) as { values: string }).values) ?? null);
    let window = snap.window;
    const slide = timeline ? group.slide : null;
    if (slide) {
      const base = (data as TimelineAnswer | null) ?? { ...this.timelineOf(group.timeline!), buckets: [] };
      const merged = dropBefore(replaceFrom(base, slide.overlay, slide.from), slide.window.after);
      data = merged;
      const first = merged.buckets[0]?.start;
      window = { after: first !== undefined ? Math.min(first, slide.window.after) : slide.window.after, before: slide.window.before };
    }
    const head = timeline && (group.head || slide) ? { at: slide?.at ?? null, state: group.head ? group.head.runner.getSnapshot().state : { kind: 'complete' as const } } : null;
    const runner = group.runner;
    const issues = sectionIssues(snap.issues, timeline ? null : (sectionOf(key) as { values: string }).values);
    return {
      question: this.question,
      state: sectionState(snap.state, issues),
      data,
      window,
      covered: snap.covered,
      coveredFraction: snap.coveredFraction,
      remaining: snap.remaining,
      estimateMs: snap.estimateMs,
      usedMs: snap.usedMs,
      parts: snap.parts,
      cachedParts: snap.cachedParts,
      issues,
      searched: snap.searched,
      settledBefore: snap.settledBefore,
      hasMore: snap.hasMore,
      sharedWith: group.sections.filter((s) => s !== TOTAL),
      afterList: false,
      head,
      refresh: null,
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
    let failure: Outcome['failure'];
    for (const g of this.groups) {
      const snap = g.runner.getSnapshot();
      const o = outcomeOf(this.query, snap);
      // Any request that fails is a part that still fails, whatever its query.
      failure ??= o.failure;
      // Requests with extra conditions answer another query than the bar's.
      if (g.also !== '') continue;
      for (const s of o.searched) searched.add(s);
      refused ??= o.refusal;
    }
    const out: Outcome = { query: this.query, searched: [...searched].sort(), refusal: refused };
    if (failure) out.failure = failure;
    outcomeStore.publish(OUTCOME_SOURCE, out);
  }
}

const OUTCOME_SOURCE = 'stats';

/**
 * Answers a request whose conditions match nothing (an empty intersection): no bucket, no value, complete.
 * Only timelines carry extra conditions; a values section would be counted without its own key's conditions,
 * so it is answered with zero only because none asks here.
 */
const NOTHING_TRANSPORT = (async (_op: string, request: StatsRequest) => {
  const q = request.query;
  const answer: StatsAnswer = { status: { complete: true, covered: { after: q.after, before: q.before }, settled_before: 0, took_ms: 0, issues: [] } };
  if (request.timeline) answer.timeline = { step: request.timeline.step, origin: request.timeline.origin, ...(request.timeline.by !== undefined ? { by: request.timeline.by } : {}), buckets: [] };
  if (request.values) answer.values = request.values.map(({ key }) => ({ key, countable: true as const, matches: 0, null: 0, values: [], truncated: false }));
  return answer;
}) as unknown as Transport;

/** The words of extra conditions that cannot be combined with the page's. */
export function clashWords(c: Extract<Combination, { kind: 'clash' }>): string {
  const unsupported = c.family === 'contains' || c.family === 'regex' ? ' Extra conditions of the `contains` and `regex` families are not supported.' : '';
  return `This count cannot be made: ${c.message}.${unsupported}`;
}

/** Fails every request of a group whose extra conditions cannot be combined with the page's. */
function clashTransport(c: Extract<Combination, { kind: 'clash' }>): Transport {
  return (async () => {
    throw new ApiError({ kind: 'rejected', error: { code: 'not_combinable', message: clashWords(c) } });
  }) as unknown as Transport;
}

/**
 * The issues of one section of a shared request: an `uncounted` issue belongs to the timeline (section
 * `timeline`) or to the values of its key (section `values`), never to the other sections. `values` is the
 * section's key, `null` for a timeline. Issues without a section (written before R5) go to every section.
 */
function sectionIssues(issues: Issue[], values: string | null): Issue[] {
  if (!issues.some((i) => i.kind === 'uncounted' && i.section !== undefined)) return issues;
  return issues.filter((i) => {
    if (i.kind !== 'uncounted' || i.section === undefined) return true;
    return values === null ? i.section === 'timeline' : i.section === 'values' && i.key === values;
  });
}

/** A request whose issues belong only to other sections is complete for this one. */
function sectionState(state: PartState, issues: Issue[]): PartState {
  if (state.kind !== 'incomplete' || state.issues === issues) return state;
  return issues.length > 0 ? { kind: 'incomplete', issues } : { kind: 'complete' };
}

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

/** The longest of some server times, once all are known. */
function longest(heads: Promise<HeadDone>[]): Promise<{ usedMs: number; matched: HeadCount | null }> {
  return Promise.all(heads).then((xs) => {
    let usedMs = 0;
    let matched: HeadCount | null = null;
    for (const x of xs) {
      if (x.usedMs > usedMs) usedMs = x.usedMs;
      matched ??= x.matched;
    }
    return { usedMs, matched };
  });
}

/**
 * The list's part of "the list goes first": while mounted, the counts of a question with free text wait
 * until `rested` is true for that question. Without a `StatsProvider` above (a list alone in a test) it does
 * nothing.
 */
export function useListGoesFirst(query: Query, rested: boolean): void {
  const c = useContext(CoordinatorContext);
  const question = questionKeyOf(query);
  useEffect(() => (c ? c.listMounted() : undefined), [c]);
  useEffect(() => {
    if (c && rested) c.listRested(question);
  }, [c, rested, question]);
}

/** The page's coordinator, for live mode's `refreshHead`. */
export function useStatsCoordinator(): StatsCoordinator {
  return useCoordinator();
}

function useCoordinator(): StatsCoordinator {
  const c = useContext(CoordinatorContext);
  if (!c) throw new Error('stats sections need a StatsProvider above them');
  return c;
}

function useSection<T>(section: StatsSection | null): SectionView<T> {
  const c = useCoordinator();
  const key = section ? sectionKey(section) : null;
  const query = useQuery();
  const question = questionKeyOf(query);
  if (import.meta.env?.DEV && section?.also) {
    // A developer's mistake: in production the section fails with the same words.
    const combined = combineConditions(query.where, section.also);
    if (combined.kind === 'clash') throw new Error(`useStatsTimeline: ${clashWords(combined)}`);
  }
  // The key alone is the encoding of extra conditions; the coordinator keeps the conditions themselves.
  if (section) c.noteAlso(section.also);
  useEffect(() => (key ? c.registerKey(key) : undefined), [c, key]);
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

/**
 * The chart's (or the services view's) timeline; `null` asks nothing. `also` adds conditions for this
 * timeline only (the expanded chart of one service).
 */
export function useStatsTimeline(timeline: TimelineRequest | null, also?: Condition[]): SectionView<TimelineAnswer> {
  const t = timeline ? { step: timeline.step, origin: timeline.origin, ...(timeline.by !== undefined ? { by: timeline.by } : {}) } : null;
  return useSection<TimelineAnswer>(t ? { timeline: t, ...(also && also.length > 0 ? { also } : {}) } : null);
}

/**
 * The matches of the current question, without a visible section: it rides on a registered timeline, or
 * adds a timeline of few buckets to the page's one `stats` request.
 */
export function useQuestionTotal(): QuestionTotal {
  const c = useCoordinator();
  useEffect(() => c.registerKey(TOTAL), [c]);
  return useReadQuestionTotal();
}

/**
 * The question's total, read-only: it registers nothing. It gives the total while some consumer asks it
 * (`useQuestionTotal`) or a timeline of the page's question is registered; else the pending total.
 */
export function useReadQuestionTotal(): QuestionTotal {
  const c = useCoordinator();
  const question = questionKeyOf(useQuery());
  const t = useSyncExternalStore(c.subscribe, c.totalSnapshot, c.totalSnapshot);
  // Between a change of question and the coordinator's next flush, the old total is not shown.
  return t.question === question ? t : pendingTotal(question);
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

/**
 * The values of one field; `null` asks nothing. `also` adds conditions for this section only (which
 * services carry a field: the service names under "the field has a value").
 */
export function useStatsValues(key: string | null, also?: Condition[]): SectionView<MergedValues> {
  return useSection<MergedValues>(key === null ? null : { values: key, ...(also && also.length > 0 ? { also } : {}) });
}
