// Following live (design 3.8): the polling loop, with no React and no browser in it. The clock, the
// transport, the list, the statistics' head refresh and the page's "jump to now" are injected, so the tests
// drive it with a manual clock and the fake plugin.
//
// While the rate fits, one poll asks `rows`, newest first, for everything after the frontier (the newest
// instant fully seen) minus a margin of one minute, so that records arriving up to a minute late still
// appear (Q-D23); rows already seen are dropped by identity and the rest are merged into the list at their
// place by time. When a poll finds more new rows than a page, live shows the head instead (Q-D25): each poll
// takes the newest page since the last one, and live says so; it switches back once the rate fits again. In
// that mode the newest page replaces the list's head while the list is at its head, so pages of different
// polls never leave gaps between them nor pile up; while the user reads further down, the list is left alone
// and only the latest page is kept aside until "Show".
// After every successful poll the chart's head is counted again over the same margin. Where no list is shown
// (the services view) nothing is polled: each update only counts the heads again, so that the counts move.
//
// One rule paces every request live sends: it is never aborted to send the next one. A poll waits for its
// answer, and the next comes `max(2 s, 5 × its server time)` after it. A head count still in flight when the
// next is due is not asked again (the coordinator skips it); the next one reaches back to where the skipped
// one would have started. Where the head count is the update itself (the services view), the next update
// waits for its answer and follows the same pace.

import { PartsRunner, rowsSpec, type Clock, type PartsSnapshot, type RowsAcc } from '../../api/parts';
import type { Transport } from '../../api/client';
import type { Query, RowsRequest } from '../../api/wire';
import { resolveRows, type LoadedRow } from '../../state/rows';
import type { HeadRefresh } from '../../state/stats';

/** Late records within this many seconds of the frontier still appear (Q-D23: one constant of the page). */
export const MARGIN_S = 60;
export const MIN_INTERVAL_MS = 2000;
/** The interval is at least this many times the server time of the last poll. */
export const INTERVAL_FACTOR = 5;
/** Rows one poll may page through (the margin included) before live shows the head instead. */
export const MAX_POLL_ROWS = 5000;
export const PAGE_ROWS = 500;
export const PAGE_BYTES = 2 * 1024 * 1024;
/** Failed polls back off up to this. */
export const MAX_FAIL_INTERVAL_MS = 60_000;
/** The rate shown in head mode is the median of this many polls. */
const RATE_READS = 5;

function median(xs: readonly number[]): number {
  const s = xs.slice().sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[m]! : (s[m - 1]! + s[m]!) / 2;
}

/**
 * The rate of a page that did not reach back over its window: from the times of its newest and oldest rows.
 * Whole seconds would cap it at a page a second (seen on `qp`: "about 500 lines a second" for thousands).
 * `covered` (seconds) when the rows span no time.
 */
export function pageRate(rows: readonly LoadedRow[], covered: number): number {
  if (rows.length < 2) return rows.length / covered;
  let lo = BigInt(rows[0]!.row.t);
  let hi = lo;
  for (const lr of rows) {
    const t = BigInt(lr.row.t);
    if (t < lo) lo = t;
    if (t > hi) hi = t;
  }
  const span = Number(hi - lo) / 1e9;
  return span > 0 ? (rows.length - 1) / span : rows.length / covered;
}

/** A tab hidden at least this long jumps to now when shown again; a shorter absence is one poll's work. */
export const HIDDEN_JUMP_MS = MARGIN_S * 1000;
/** How long a notice ("… showing now") stays. */
export const NOTICE_MS = 10_000;

/** What the poller needs of the list (`listHandle` and the store of loaded rows). */
export interface LiveList {
  current(): { key: string; head: LoadedRow | null; atHead: boolean; topLetGo: boolean } | null;
  /** The rows the list holds for this key, or `null` when the store holds another question's. */
  loaded(key: string): readonly LoadedRow[] | null;
  /** Rows oldest first, merged at their place by time and identity; returns how many were added. */
  add(rows: readonly LoadedRow[]): number;
  /** Rows newest first become the list's newest end (every row held before is let go); false if refused. */
  replaceHead(rows: readonly LoadedRow[]): boolean;
  goToHead(): void;
  subscribe(l: () => void): () => void;
}

export interface LiveQuestion {
  query: Query;
  rangeSeconds: number;
}

export interface PollerEnv {
  transport: Transport;
  /** Timers and the duration of calls. */
  clock: Clock;
  /** The page's clock (milliseconds since the epoch): `fakenow` or the real time. */
  wallNow(): number;
  list: LiveList;
  /**
   * The statistics coordinator's `refreshHead`: count the chart's head again over `[from, to)`. Skipped while
   * an earlier head count is in flight; `settled` says when the counts in flight are done.
   */
  refreshHead(from: number, to: number, rangeSeconds: number): HeadRefresh;
  /** Resolve the relative range again: the list opens at the new newest end, the statistics recount. */
  jumpToNow(): void;
  random?: () => number;
}

export type Phase =
  | 'off'
  /** Waiting for the list to show the question's newest rows. */
  | 'starting'
  | 'waiting'
  | 'polling'
  | 'busy'
  /** A poll failed and the runner tries it again by itself. */
  | 'retrying'
  /** Polls fail; live keeps trying at a slower pace. */
  | 'failing'
  /** The agent refuses the question itself (the query bar says why): asking again cannot help. */
  | 'refused'
  | 'hidden';

/** `all`: every line, late ones included. `head`: the newest page at each poll (Q-D25). */
export type Mode = 'all' | 'head';

export interface LiveSnapshot {
  phase: Phase;
  mode: Mode;
  /** Matching lines a second, as the last poll saw them (shown in `head` mode). */
  rate: number | null;
  /** New lines that came while the view was away from the head: "N new lines". */
  waiting: number;
  /** When the last poll succeeded (page clock, ms): "up to date as of …". */
  upToDateAt: number | null;
  intervalMs: number;
  /** Server time of the last poll (`took_ms`, else what the page saw). */
  lastTookMs: number | null;
  failures: number;
  message: string | null;
  notice: string | null;
  /** Rows the last poll added, for the polite announcement. */
  lastNew: number;
  polls: number;
  requests: number;
  delivered: number;
}

const INITIAL: LiveSnapshot = {
  phase: 'off',
  mode: 'all',
  rate: null,
  waiting: 0,
  upToDateAt: null,
  intervalMs: MIN_INTERVAL_MS,
  lastTookMs: null,
  failures: 0,
  message: null,
  notice: null,
  lastNew: 0,
  polls: 0,
  requests: 0,
  delivered: 0,
};

const NS = 1_000_000_000n;

/** "45 seconds", "12 minutes", "3 hours": an absence, rounded down. */
export function absenceWords(ms: number): string {
  const s = Math.floor(ms / 1000);
  if (s < 120) return `${s} seconds`;
  if (s < 7200) return `${Math.floor(s / 60)} minutes`;
  return `${Math.floor(s / 3600)} hours`;
}

/** The newest page of two pages newest first, by identity and time; among one instant `a` comes first. */
export function newestPage(a: readonly LoadedRow[], b: readonly LoadedRow[]): LoadedRow[] {
  const ids = new Set<string>();
  const all: { lr: LoadedRow; t: bigint }[] = [];
  for (const list of [a, b])
    for (const lr of list) {
      if (ids.has(lr.row.id)) continue;
      ids.add(lr.row.id);
      all.push({ lr, t: BigInt(lr.row.t) });
    }
  // A stable sort keeps the plugin's order among rows of one instant.
  all.sort((x, y) => (x.t > y.t ? -1 : x.t < y.t ? 1 : 0));
  const out: LoadedRow[] = [];
  for (const x of all) {
    if (out.length === PAGE_ROWS) break;
    out.push(x.lr);
  }
  return out;
}

export class LivePoller {
  private snap: LiveSnapshot = INITIAL;
  private listeners = new Set<() => void>();
  private runner: PartsRunner<'rows', RowsAcc>;
  private offRunner: (() => void) | null = null;
  private offList: (() => void) | null = null;
  private timer: unknown = null;

  private question: LiveQuestion | null = null;
  private enabled = false;
  private hidden = false;
  private hiddenAt: number | null = null;
  private noticeAt: number | null = null;

  /** The list's key the state below belongs to; `null` until seeded. */
  private seededKey: string | null = null;
  /** Seconds: every row before it that arrived by the last complete poll has been seen. */
  private frontier = 0;
  /** Ids seen at or after `frontier - MARGIN_S`, with their times, so the margin is not delivered twice. */
  private seen = new Map<string, bigint>();
  /** Head mode: the rates of the last polls (`RATE_READS`). */
  private rates: number[] = [];
  /** The list had let go of its top at the last look: when it reloads its top, live seeds again. */
  private topWasLetGo = false;
  private inflight: { request: RowsRequest; mode: Mode; from: number } | null = null;
  /**
   * The newest page known while the list does not hold every line (head mode, or a page still kept aside),
   * newest first: the next page continues it when a poll covered its whole window.
   */
  private lastPage: LoadedRow[] | null = null;
  /** The newest page, kept while the user reads further down; "Show" puts it at the list's head. */
  private aside: LoadedRow[] | null = null;
  /**
   * Seconds: head mode did not read every row before this. Back to every line, polls start here instead of
   * a minute back until the margin has passed it: those rows are not new, and asking for them again would
   * find more than a page and switch back to head mode at once.
   */
  private headEnd: number | null = null;
  /** Seconds: where no list is shown, the end of the last head counted again; `null` while a list is shown. */
  private headsFrontier: number | null = null;
  /** Seconds: the start of the oldest head count skipped since the last one asked; the next reaches back to it. */
  private headFrom: number | null = null;
  /** Where no list is shown: bumped to forget a head count the update waits for. */
  private headWait = 0;

  constructor(private readonly env: PollerEnv) {
    // Counted here so that busy answers and failed attempts count as requests too.
    const transport: Transport = (op, request, signal) => {
      this.snap = { ...this.snap, requests: this.snap.requests + 1 };
      return env.transport(op, request, signal);
    };
    this.runner = new PartsRunner(rowsSpec, { transport, clock: env.clock, ...(env.random ? { random: env.random } : {}) });
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  getSnapshot = (): LiveSnapshot => this.snap;

  setQuestion(q: LiveQuestion): void {
    if (this.question && this.question.query !== q.query) {
      this.headsFrontier = null;
      this.headFrom = null;
    }
    this.question = q;
  }

  /** Live on (relative range, newest first, not paused) or off. A query change starts afresh. */
  setEnabled(on: boolean): void {
    if (on === this.enabled) return;
    this.enabled = on;
    if (on) {
      this.offList ??= this.env.list.subscribe(this.onList);
      this.set({ phase: this.hidden ? 'hidden' : 'starting' });
      this.tick();
    } else {
      this.halt();
      this.set({ phase: 'off', message: null, notice: null });
    }
  }

  /** Page Visibility: a hidden tab does not poll; shown again after a while, the page jumps to now. */
  setHidden(hidden: boolean): void {
    if (hidden === this.hidden) return;
    this.hidden = hidden;
    if (!this.enabled) return;
    if (hidden) {
      this.hiddenAt = this.env.wallNow();
      this.halt();
      this.set({ phase: 'hidden' });
      return;
    }
    const away = this.hiddenAt === null ? 0 : this.env.wallNow() - this.hiddenAt;
    this.hiddenAt = null;
    if (away >= HIDDEN_JUMP_MS) this.jump(`${absenceWords(away)} without updates; showing now`);
    else {
      this.set({ phase: 'starting' });
      this.tick();
    }
  }

  /**
   * "N new lines": the page kept aside replaces the list's head, then the list goes to its head (it reloads
   * a head it let go; live then seeds again).
   */
  showNew(): void {
    const page = this.aside;
    this.aside = null;
    // The list's head is the page now, not a reload of its window: no seeding again.
    if (page && this.env.list.replaceHead(page)) this.topWasLetGo = false;
    this.env.list.goToHead();
    this.set({ waiting: 0 });
  }

  /** A failing poll asked again now. */
  retryNow(): void {
    if (this.snap.phase !== 'failing') return;
    this.clearTimer();
    this.tick();
  }

  /** Stops every timer and request, and lets go of everything held. Reusable afterwards. */
  dispose(): void {
    this.enabled = false;
    this.halt();
    this.offList?.();
    this.offList = null;
    this.resetQuestionState();
    this.runner.dispose();
    this.hidden = false;
    this.hiddenAt = null;
    this.headsFrontier = null;
    this.headFrom = null;
    this.set(INITIAL);
  }

  // -- internals --

  private onList = (): void => {
    if (!this.enabled || this.hidden) return;
    const cur = this.env.list.current();
    if (!cur) return;
    // A changed question starts afresh (3.9); the new list is seeded once it shows its head.
    if (this.seededKey !== null && cur.key !== this.seededKey) {
      this.abortPoll();
      this.resetQuestionState();
      this.set({ phase: 'starting', waiting: 0, mode: 'all', rate: null, message: null });
      this.schedule(0);
      return;
    }
    // The list reloaded its top from its window, without the rows live had added beyond it: seed again, so
    // that the next poll brings them back (merged by identity).
    if (this.seededKey !== null && this.topWasLetGo && !cur.topLetGo) {
      this.topWasLetGo = false;
      this.seededKey = null;
      if (this.inflight === null) this.schedule(0);
    } else this.topWasLetGo = cur.topLetGo;
    // Back at the head by scrolling: the page kept aside is shown at once.
    if (cur.atHead && this.aside && cur.key === this.seededKey) {
      const page = this.aside;
      this.aside = null;
      this.env.list.replaceHead(page);
    }
    if (cur.atHead && this.snap.waiting > 0) this.set({ waiting: 0 });
    if (this.snap.phase === 'starting' && this.inflight === null && (this.timer === null || this.seededKey === null)) this.schedule(0);
  };

  private tick = (): void => {
    this.timer = null;
    if (!this.enabled || this.hidden || this.inflight) return;
    // An update of the counts alone waits for its answer; the answer schedules the next.
    this.headWait++;
    if (!this.question) return this.set({ phase: 'starting' });
    const cur = this.env.list.current();
    if (!cur) return this.refreshHeadsOnly();
    this.headsFrontier = null;
    if (cur.key !== this.seededKey && !this.seed(cur)) return this.set({ phase: 'starting' });
    this.poll();
  };

  /**
   * No list is shown: the heads of the timelines are counted again from the last one (a minute back, as a
   * poll would ask). The update waits for that count's answer (or for the count still in flight), and the
   * next follows at `max(2 s, 5 × its server time)`, the pace of a poll. Nothing is seeded: a list shown
   * again is seeded afresh, since it reloads from its window without the rows live added before.
   */
  private refreshHeadsOnly(): void {
    const q = this.question!;
    if (this.seededKey !== null) this.resetQuestionState();
    const before = Math.floor(this.env.wallNow() / 1000) + 1;
    const start = this.headsFrontier ?? q.query.before;
    const from = Math.min(Math.max(start - MARGIN_S, before - q.rangeSeconds), before - 1);
    this.headsFrontier = before;
    const asked = this.countHead(from, before);
    const wait = this.headWait;
    this.set({ phase: 'polling', failures: 0, message: null, lastNew: 0, polls: this.snap.polls + 1 });
    void asked.settled.then(({ usedMs }) => {
      if (wait !== this.headWait || !this.enabled || this.hidden) return;
      const intervalMs = Math.max(MIN_INTERVAL_MS, INTERVAL_FACTOR * usedMs);
      // `upToDateAt` speaks of the list's lines, which nothing here read.
      this.set({ phase: 'waiting', intervalMs, lastTookMs: usedMs });
      this.schedule(intervalMs);
    });
  }

  /** Counts the heads again over `[from, before)`, reaching back to a count skipped since the last one asked. */
  private countHead(from: number, before: number): HeadRefresh {
    const start = this.headFrom === null ? from : Math.min(from, this.headFrom);
    const r = this.env.refreshHead(start, before, this.question!.rangeSeconds);
    this.headFrom = r.skipped ? start : null;
    return r;
  }

  /** Takes the list's rows as seen. Needs the list to show its head, or to be empty at its end. */
  private seed(cur: NonNullable<ReturnType<LiveList['current']>>): boolean {
    if (!cur.head && !cur.atHead) return false;
    const loaded = this.env.list.loaded(cur.key);
    if (!loaded || !this.question) return false;
    this.resetQuestionState();
    this.seededKey = cur.key;
    this.topWasLetGo = cur.topLetGo;
    this.frontier = this.question.query.before;
    const cutoff = BigInt(this.frontier - MARGIN_S) * NS;
    for (const lr of loaded) {
      const t = BigInt(lr.row.t);
      if (t >= cutoff) this.seen.set(lr.row.id, t);
    }
    return true;
  }

  private poll(): void {
    const q = this.question!;
    const before = Math.floor(this.env.wallNow() / 1000) + 1;
    const floor = before - q.rangeSeconds;
    const from = Math.min(Math.max(this.frontier - MARGIN_S, floor), before - 1);
    const mode = this.snap.mode;
    // In head mode only the time since the last poll is asked, and only its newest page. The frontier is the
    // second after the last poll's moment, whose rows may have come after it: that second is asked again.
    const after =
      mode === 'head' ? Math.min(Math.max(this.frontier - 1, floor), before - 1) : this.headEnd !== null ? Math.min(Math.max(from, this.headEnd), before - 1) : from;
    const request: RowsRequest = {
      op: 'rows',
      query: { ...q.query, after, before },
      limit: PAGE_ROWS,
      direction: 'backward',
      max_bytes: PAGE_BYTES,
    };
    this.inflight = { request, mode, from };
    this.offRunner = this.runner.subscribe(this.onRunner);
    this.set({ phase: 'polling', polls: this.snap.polls + 1 });
    this.runner.ask(request, { target: mode === 'head' ? PAGE_ROWS : MAX_POLL_ROWS });
  }

  private onRunner = (): void => {
    if (!this.inflight) return;
    const s = this.runner.getSnapshot();
    const st = s.state;
    switch (st.kind) {
      case 'idle':
      case 'loading':
        return;
      case 'busy':
        return this.set({ phase: 'busy' });
      case 'counting':
        // The 20-second rule stopped a poll: take what it found, as when the bound is reached.
        if (st.waiting === 'budget') return this.endPoll(s, false);
        return;
      case 'failed':
        if (st.retryAt !== null) return this.set({ phase: 'retrying', message: st.message });
        return this.endFailed(s);
      case 'complete':
      case 'incomplete':
        return this.endPoll(s, !s.hasMore);
    }
  };

  private endFailed(s: PartsSnapshot<RowsAcc>): void {
    const message = s.state.kind === 'failed' ? s.state.message : null;
    // A refused question fails the same way every time; a changed question starts afresh (`onList`).
    if (s.state.kind === 'failed' && s.state.failure.kind === 'rejected') {
      this.abortPoll();
      this.set({ phase: 'refused', message, lastTookMs: s.usedMs });
      return;
    }
    const base = Math.max(MIN_INTERVAL_MS, INTERVAL_FACTOR * s.usedMs);
    this.abortPoll();
    const failures = this.snap.failures + 1;
    const intervalMs = Math.min(MAX_FAIL_INTERVAL_MS, Math.max(base, base * 2 ** failures));
    this.set({ phase: 'failing', failures, message, intervalMs, lastTookMs: s.usedMs });
    this.schedule(intervalMs);
  }

  /** `caughtUp`: the poll covered its whole window. */
  private endPoll(s: PartsSnapshot<RowsAcc>, caughtUp: boolean): void {
    const { request, mode, from } = this.inflight!;
    const took = s.usedMs;
    // Newest first, as the backward walk gave them.
    const rows = s.data ? resolveRows(s.data) : [];
    this.abortPoll();
    const before = request.query.before;
    const since = Math.max(1, before - this.frontier);
    const base = Math.max(MIN_INTERVAL_MS, INTERVAL_FACTOR * took);

    const unseen = rows.filter((lr) => !this.seen.has(lr.row.id));
    let nextMode: Mode = mode;
    let rate: number;
    if (mode === 'all') {
      if (!caughtUp || unseen.length > PAGE_ROWS) {
        nextMode = 'head';
        // Not caught up: the rows found cover only the newest part of the window.
        const covered = s.covered ? Math.max(1, before - s.covered.after) : since;
        rate = caughtUp ? unseen.length / since : pageRate(rows, covered);
      } else rate = unseen.length / since;
    } else {
      const covered = s.covered ? Math.max(1, before - s.covered.after) : since;
      rate = caughtUp ? unseen.length / since : pageRate(rows, covered);
      // Back to every line when a poll's new rows fit and a poll with the margin would fit its bound.
      if (caughtUp && rate * (MARGIN_S + base / 1000) <= MAX_POLL_ROWS / 2) nextMode = 'all';
    }

    // The rate of one page swings with the bursts of the stream; the median of the last few reads steadily.
    if (nextMode === 'head') {
      this.rates.push(rate);
      if (this.rates.length > RATE_READS) this.rates.shift();
      rate = median(this.rates);
    } else this.rates = [];

    for (const lr of unseen) this.seen.set(lr.row.id, BigInt(lr.row.t));
    this.frontier = before;
    if (mode === 'head' || nextMode === 'head') this.headEnd = before - 1;
    else if (this.headEnd !== null && this.frontier - MARGIN_S >= this.headEnd) this.headEnd = null;
    // Kept over the margin in head mode too: back to every line, polls reach back to the margin again once
    // it has passed `headEnd`.
    const cutoff = BigInt(this.frontier - MARGIN_S) * NS;
    for (const [id, t] of this.seen) if (t < cutoff) this.seen.delete(id);

    const cur = this.env.list.current();
    const sameList = cur !== null && cur.key === this.seededKey;
    if (nextMode === 'head' || this.aside) {
      // The rows of a poll that covered its whole window join the page before it with no gap between them;
      // otherwise the newest rows found are a page of their own (the list loads what is below it).
      const page = caughtUp && this.lastPage ? newestPage(rows, this.lastPage) : rows.slice(0, PAGE_ROWS);
      this.lastPage = page;
      if (sameList && cur.atHead) {
        this.aside = null;
        this.env.list.replaceHead(page);
      } else if (sameList) this.aside = page;
    } else {
      // Every line again: the list holds them all; the rows since the last page follow it with no gap.
      this.lastPage = null;
      if (sameList && unseen.length > 0) this.env.list.add(unseen.slice().reverse());
    }
    const waiting = sameList && !cur.atHead ? this.snap.waiting + unseen.length : 0;
    const notice = this.noticeAt !== null && this.env.wallNow() - this.noticeAt >= NOTICE_MS ? null : this.snap.notice;
    if (notice === null) this.noticeAt = null;
    this.set({
      phase: 'waiting',
      mode: nextMode,
      rate,
      waiting,
      upToDateAt: this.env.wallNow(),
      failures: 0,
      message: null,
      intervalMs: base,
      lastTookMs: took,
      notice,
      lastNew: unseen.length,
      delivered: this.snap.delivered + unseen.length,
    });
    this.countHead(from, before);
    this.schedule(base);
  }

  /** Back to now: the page resolves its range again, the list reopens at the newest end, live seeds again. */
  private jump(notice: string | null): void {
    this.halt();
    this.resetQuestionState();
    this.headsFrontier = null;
    this.headFrom = null;
    this.noticeAt = notice ? this.env.wallNow() : null;
    this.set({ phase: this.enabled && !this.hidden ? 'starting' : this.snap.phase, waiting: 0, mode: 'all', rate: null, message: null, notice, failures: 0 });
    this.env.jumpToNow();
    // The list reopens a render later; its change of key wakes the poller sooner (`onList`).
    this.schedule(MIN_INTERVAL_MS);
  }

  private resetQuestionState(): void {
    this.seededKey = null;
    this.lastPage = null;
    this.aside = null;
    this.headEnd = null;
    this.seen.clear();
    this.rates = [];
    this.frontier = 0;
    this.topWasLetGo = false;
  }

  private halt(): void {
    this.abortPoll();
    this.clearTimer();
    this.headWait++;
  }

  /** The runner drops the answer of a question it no longer asks. */
  private abortPoll(): void {
    this.offRunner?.();
    this.offRunner = null;
    this.inflight = null;
    this.runner.clear();
  }

  private schedule(ms: number): void {
    this.clearTimer();
    if (!this.enabled || this.hidden) return;
    this.timer = this.env.clock.setTimeout(this.tick, ms);
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      this.env.clock.clearTimeout(this.timer);
      this.timer = null;
    }
  }

  private set(patch: Partial<LiveSnapshot>): void {
    this.snap = { ...this.snap, ...patch };
    for (const l of [...this.listeners]) l();
  }
}
