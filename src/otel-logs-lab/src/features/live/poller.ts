// Following live (design 3.8): the polling loop, with no React and no browser in it. The clock, the
// transport, the list and the page's "jump to now" are injected, so the tests drive it with a manual clock
// and the fake plugin.
//
// One poll asks `rows`, newest first, for everything after the frontier (the newest instant fully seen)
// minus a margin of one minute, so that records arriving up to a minute late still appear (Q-D23). Rows
// already delivered are dropped by identity. A poll pages until it is caught up or holds MAX_POLL_ROWS;
// beyond that the page says "many new lines" instead of adding rows with a hole below them.

import { PartsRunner, rowsSpec, type Clock, type PartsSnapshot, type RowsAcc } from '../../api/parts';
import type { Transport } from '../../api/client';
import type { Query, RowsRequest } from '../../api/wire';
import { resolveRows, type LoadedRow } from '../../state/rows';

/** Late records within this many seconds of the frontier still appear (Q-D23: one constant of the page). */
export const MARGIN_S = 60;
export const MIN_INTERVAL_MS = 2000;
/** The interval is at least this many times the server time of the last poll. */
export const INTERVAL_FACTOR = 5;
/** Rows that wait behind "N new lines"; beyond this they are dropped and the page offers a jump. */
export const MAX_BUFFER = 5000;
/** Rows one poll may page through before it gives up on catching up. */
export const MAX_POLL_ROWS = 5000;
export const PAGE_ROWS = 500;
export const PAGE_BYTES = 2 * 1024 * 1024;
/** Failed polls back off up to this. */
export const MAX_FAIL_INTERVAL_MS = 60_000;
/** A tab hidden at least this long jumps to now when shown again; a shorter absence is one poll's work. */
export const HIDDEN_JUMP_MS = MARGIN_S * 1000;
/** How long a notice ("… showing now") stays. */
export const NOTICE_MS = 10_000;

/**
 * While live, the page's range is resolved again so that the chart and the total follow (the stats
 * coordinator cannot yet count only the head; see the report). Never more often than a minute, and for
 * long ranges about once per sixtieth of the range, roughly once per chart bucket.
 */
export function slideEveryMs(rangeSeconds: number): number {
  return Math.max(60_000, (rangeSeconds * 1000) / 60);
}

/** What the poller needs of the list (`listHandle` and the store of loaded rows). */
export interface LiveList {
  current(): { key: string; head: LoadedRow | null; atHead: boolean } | null;
  /** The rows the list holds for this key, or `null` when the store holds another question's. */
  loaded(key: string): readonly LoadedRow[] | null;
  holds(id: string): boolean;
  addAtHead(rows: readonly LoadedRow[]): number;
  goToHead(): void;
  subscribe(l: () => void): () => void;
}

export interface LiveQuestion {
  query: Query;
  rangeSeconds: number;
  /** When the page resolved its window (page clock, milliseconds). */
  resolvedAt: number;
}

export interface PollerEnv {
  transport: Transport;
  /** Timers and the duration of calls. */
  clock: Clock;
  /** The page's clock (milliseconds since the epoch): `fakenow` or the real time. */
  wallNow(): number;
  list: LiveList;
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
  /** More new rows than one poll or the buffer holds: polling stops until the user jumps. */
  | 'behind'
  | 'hidden';

export interface LiveSnapshot {
  phase: Phase;
  /** Rows waiting behind "N new lines". */
  buffered: number;
  /** The buffer overflowed or a poll could not catch up: "many new lines: jump to newest". */
  many: boolean;
  intervalMs: number;
  /** Server time of the last poll (`took_ms`, else what the page saw). */
  lastTookMs: number | null;
  failures: number;
  message: string | null;
  notice: string | null;
  /** Rows added by the last poll (to the list or the buffer), for the polite announcement. */
  lastNew: number;
  polls: number;
  requests: number;
  delivered: number;
}

const INITIAL: LiveSnapshot = {
  phase: 'off',
  buffered: 0,
  many: false,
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

function byTimeDesc(a: LoadedRow, b: LoadedRow): number {
  const ta = BigInt(a.row.t);
  const tb = BigInt(b.row.t);
  return ta < tb ? 1 : ta > tb ? -1 : a.row.id < b.row.id ? 1 : a.row.id > b.row.id ? -1 : 0;
}

/** "45 seconds", "12 minutes", "3 hours": an absence, rounded down. */
export function absenceWords(ms: number): string {
  const s = Math.floor(ms / 1000);
  if (s < 120) return `${s} seconds`;
  if (s < 7200) return `${Math.floor(s / 60)} minutes`;
  return `${Math.floor(s / 3600)} hours`;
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
  /** The page's clock at the last jump: the question's `resolvedAt` reaches the poller a render later. */
  private jumpedAt = Number.NEGATIVE_INFINITY;

  /** The list's key the state below belongs to; `null` until seeded. */
  private seededKey: string | null = null;
  /** Seconds: every row before it that arrived by the last complete poll has been seen. */
  private frontier = 0;
  /** Ids seen at or after `frontier - MARGIN_S`, with their times, so the margin is not delivered twice. */
  private seen = new Map<string, bigint>();
  private buffer = new Map<string, LoadedRow>();
  /** The row at the list's top as far as live knows; when the list no longer holds it, the top was let go. */
  private topId: string | null = null;
  private inflight: RowsRequest | null = null;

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
    this.question = q;
  }

  /** Live on (relative range, newest first, not paused) or off. Off keeps the buffer; a query change clears it. */
  setEnabled(on: boolean): void {
    if (on === this.enabled) return;
    this.enabled = on;
    if (on) {
      this.offList ??= this.env.list.subscribe(this.onList);
      this.set({ phase: this.hidden ? 'hidden' : 'starting' });
      this.tick();
    } else {
      this.halt();
      this.set({ phase: 'off', message: null });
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

  /** The "N new lines" button: the waiting rows go in at the head and the list goes there. */
  showNew(): void {
    if (this.snap.many) return this.jump(null);
    if (this.buffer.size === 0) return this.env.list.goToHead();
    const cur = this.env.list.current();
    if (!cur || cur.key !== this.seededKey || (this.topId !== null && !this.env.list.holds(this.topId))) return this.jump(null);
    this.flushTo(cur.key);
    this.env.list.goToHead();
  }

  /** Stops every timer and request, and lets go of everything held. */
  dispose(): void {
    this.enabled = false;
    this.halt();
    this.offList?.();
    this.offList = null;
    this.resetQuestionState();
    this.runner.dispose();
    this.hidden = false;
    this.hiddenAt = null;
    this.set(INITIAL);
  }

  // -- internals --

  private onList = (): void => {
    if (!this.enabled || this.hidden) return;
    const cur = this.env.list.current();
    // A changed question clears "N new lines" (3.9); the new list is seeded once it shows its head.
    if (this.seededKey !== null && cur && cur.key !== this.seededKey) {
      this.abortPoll();
      this.resetQuestionState();
      this.set({ phase: 'starting', buffered: 0, many: false, message: null });
      this.schedule(0);
      return;
    }
    if (this.snap.phase === 'starting' && this.inflight === null && (this.timer === null || this.seededKey === null)) this.schedule(0);
  };

  private tick = (): void => {
    this.timer = null;
    if (!this.enabled || this.hidden || this.inflight || this.snap.phase === 'behind') return;
    const cur = this.env.list.current();
    if (!cur || !this.question) return this.set({ phase: 'starting' });
    if (cur.key !== this.seededKey && !this.seed(cur)) return this.set({ phase: 'starting' });
    // The range slides when nobody is reading below the head: the list reopens at the new newest end.
    const resolvedAt = Math.max(this.question.resolvedAt, this.jumpedAt);
    if (cur.atHead && this.buffer.size === 0 && this.env.wallNow() - resolvedAt >= slideEveryMs(this.question.rangeSeconds))
      return this.jump(null);
    this.poll();
  };

  /** Takes the list's rows as seen. Needs the list to show its head, or to be empty at its end. */
  private seed(cur: NonNullable<ReturnType<LiveList['current']>>): boolean {
    if (!cur.head && !cur.atHead) return false;
    const loaded = this.env.list.loaded(cur.key);
    if (!loaded || !this.question) return false;
    this.resetQuestionState();
    this.seededKey = cur.key;
    this.frontier = this.question.query.before;
    const cutoff = BigInt(this.frontier - MARGIN_S) * NS;
    for (const lr of loaded) {
      const t = BigInt(lr.row.t);
      if (t >= cutoff) this.seen.set(lr.row.id, t);
    }
    this.topId = cur.head?.row.id ?? null;
    return true;
  }

  private poll(): void {
    const q = this.question!;
    const nowS = Math.floor(this.env.wallNow() / 1000);
    const before = nowS + 1;
    const after = Math.max(this.frontier - MARGIN_S, before - q.rangeSeconds);
    const request: RowsRequest = {
      op: 'rows',
      query: { ...q.query, after: Math.min(after, before - 1), before },
      limit: PAGE_ROWS,
      direction: 'backward',
      max_bytes: PAGE_BYTES,
    };
    this.inflight = request;
    this.offRunner = this.runner.subscribe(this.onRunner);
    this.set({ phase: 'polling', polls: this.snap.polls + 1 });
    this.runner.ask(request, { target: MAX_POLL_ROWS });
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
        // The 20-second rule stopped a poll: it could not catch up.
        if (st.waiting === 'budget') return this.endPoll(s, 'behind');
        return;
      case 'failed':
        if (st.retryAt !== null) return this.set({ phase: 'retrying', message: st.message });
        return this.endPoll(s, 'failed');
      case 'complete':
      case 'incomplete':
        return this.endPoll(s, s.hasMore ? 'behind' : 'done');
    }
  };

  private endPoll(s: PartsSnapshot<RowsAcc>, how: 'done' | 'behind' | 'failed'): void {
    const request = this.inflight!;
    const message = s.state.kind === 'failed' ? s.state.message : null;
    const took = s.usedMs;
    const rows = how === 'done' && s.data ? resolveRows(s.data) : [];
    this.abortPoll();
    this.snap = { ...this.snap, lastTookMs: took };
    const base = Math.max(MIN_INTERVAL_MS, INTERVAL_FACTOR * took);
    if (how === 'failed') {
      const failures = this.snap.failures + 1;
      const intervalMs = Math.min(MAX_FAIL_INTERVAL_MS, Math.max(base, base * 2 ** failures));
      this.set({ phase: 'failing', failures, message, intervalMs });
      return this.schedule(intervalMs);
    }
    if (how === 'behind') {
      this.buffer.clear();
      return this.set({ phase: 'behind', many: true, buffered: 0, message: null, failures: 0, intervalMs: base });
    }
    const fresh: LoadedRow[] = [];
    for (const lr of rows) {
      if (this.seen.has(lr.row.id)) continue;
      this.seen.set(lr.row.id, BigInt(lr.row.t));
      fresh.push(lr);
    }
    this.frontier = request.query.before;
    const cutoff = BigInt(this.frontier - MARGIN_S) * NS;
    for (const [id, t] of this.seen) if (t < cutoff) this.seen.delete(id);
    const notice = this.noticeAt !== null && this.env.wallNow() - this.noticeAt >= NOTICE_MS ? null : this.snap.notice;
    if (notice === null) this.noticeAt = null;
    this.set({ phase: 'waiting', failures: 0, message: null, intervalMs: base, notice, lastNew: fresh.length, delivered: this.snap.delivered + fresh.length });
    this.deliver(fresh);
    if (this.snap.phase === 'waiting') this.schedule(base);
  }

  /** New rows go in at the head when the view is there, else they wait behind "N new lines". */
  private deliver(fresh: LoadedRow[]): void {
    const cur = this.env.list.current();
    if (!cur || cur.key !== this.seededKey) return;
    // The list let go of its top and loaded it again without the rows live had added: start from now.
    if (cur.atHead && this.topId !== null && !this.env.list.holds(this.topId)) return this.jump(null);
    for (const lr of fresh) this.buffer.set(lr.row.id, lr);
    if (cur.atHead) {
      if (this.buffer.size > 0) this.flushTo(cur.key);
      return;
    }
    if (this.buffer.size > MAX_BUFFER) {
      this.buffer.clear();
      return this.set({ phase: 'behind', many: true, buffered: 0 });
    }
    this.set({ buffered: this.buffer.size });
  }

  private flushTo(key: string): void {
    const rows = [...this.buffer.values()].sort(byTimeDesc);
    this.buffer.clear();
    if (this.env.list.current()?.key !== key) return;
    this.env.list.addAtHead(rows);
    if (rows[0]) this.topId = rows[0].row.id;
    this.set({ buffered: 0 });
  }

  /** Back to now: the page resolves its range again, the list reopens at the newest end, live seeds again. */
  private jump(notice: string | null): void {
    this.abortPoll();
    this.clearTimer();
    this.resetQuestionState();
    this.jumpedAt = this.env.wallNow();
    this.noticeAt = notice ? this.jumpedAt : null;
    this.set({ phase: this.enabled && !this.hidden ? 'starting' : this.snap.phase, buffered: 0, many: false, message: null, notice, failures: 0 });
    this.env.jumpToNow();
    // The list reopens a render later; its change of key wakes the poller sooner (`onList`).
    this.schedule(MIN_INTERVAL_MS);
  }

  private resetQuestionState(): void {
    this.seededKey = null;
    this.seen.clear();
    this.buffer.clear();
    this.topId = null;
    this.frontier = 0;
  }

  private halt(): void {
    this.abortPoll();
    this.clearTimer();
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
