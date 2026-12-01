// The list's session for the current question, with its two feeders (design 3.5, 3.9). A new session
// starts when the question changes (query, range or order), when the address's anchor is changed by someone
// else (a link, back and forward, `openListAt` from the chart or "go to time"), or when the list itself asks.
//
// The list keeps `anchor` current while the user scrolls. A question changed by the user therefore finds the
// list's own last anchor in the address: that one is not followed, and the list returns to the end where its
// order starts (3.9). A zoom (the same conditions and order, a range inside the old one) keeps the rows that
// fall in the new range, and the row at the top of the view.

import { useCallback, useEffect, useEffectEvent, useMemo, useState, useSyncExternalStore } from 'react';
import { PartsRunner, forgetRows, questionKey, rowsSpec, stableStringify, type RowsAcc } from '../../api/parts';
import { usePartsEnv, type PartsView } from '../../api/useParts';
import type { Query, RowsRequest } from '../../api/wire';
import { usePublishOutcome } from '../../state/outcome';
import { useQuery } from '../../state/query';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { useOwnParams } from '../../state/store';
import { END, formatAnchor, parseAnchor, type Start } from './anchor';
import { ListSession, type Order, type Take } from './session';

/** Which anchor values in the address are the list's own. */
export class Place {
  constructor(
    /** The anchor the list holds: the one it opened at, or last wrote. */
    public seen: string | null,
    /** The address's anchor when the session opened, until the list's own replaces it. */
    public before: string | null,
  ) {}

  isExternal(anchor: string | null): boolean {
    return anchor !== this.seen && anchor !== this.before;
  }

  /** The list writes `anchor`; reading it back is not a change by someone else. */
  wrote(anchor: string | null): void {
    this.seen = anchor;
    this.before = anchor;
  }
}

interface Opened {
  session: ListSession;
  place: Place;
  /** Said once above the list: an anchor that could not be read. */
  note: string | null;
  /**
   * The rows of the question before, when only its window moved (a relative range resolved anew, as Refresh
   * and live do): shown, marked as of their time, if this question's first answer fails.
   */
  previous?: { rows: readonly LoadedRow[]; asOf: number };
}

const UNREADABLE = 'The place in the link could not be read; the list opens at its start.';

function open(key: string, query: Query, order: Order, start: Start, before: string | null, note: string | null): Opened {
  return { session: new ListSession(key, query, order, start), place: new Place(formatAnchor(start), before), note };
}

/** The same conditions, text and order: only the window differs. */
function sameButWindow(a: ListSession, query: Query, order: Order): boolean {
  return a.order === order && stableStringify({ where: a.query.where, text: a.query.text ?? null }) === stableStringify({ where: query.where, text: query.text ?? null });
}

/** A zoom: only the window changed, and the new one lies inside the old one. */
function isZoom(a: ListSession, query: Query, order: Order): boolean {
  return sameButWindow(a, query, order) && query.after >= a.query.after && query.before <= a.query.before;
}

/** What a question that only moved its window may fall back to: the rows held, or what the one before had. */
function previousOf(prev: Opened, query: Query, order: Order): Opened['previous'] {
  if (!sameButWindow(prev.session, query, order)) return undefined;
  if (prev.session.window.size > 0) return { rows: prev.session.window.rows, asOf: prev.session.query.before };
  return prev.previous;
}

function keepFor(prev: Opened, key: string, query: Query, order: Order): Opened | null {
  if (!isZoom(prev.session, query, order)) return null;
  const lo = BigInt(query.after) * 1_000_000_000n;
  const hi = BigInt(query.before) * 1_000_000_000n;
  const rows = prev.session.window.rows.filter((r) => {
    const t = BigInt(r.row.t);
    return t >= lo && t < hi;
  });
  if (rows.length === 0) return null;
  const top = prev.place.seen !== null && rows.some((r) => r.row.id === prev.place.seen) ? prev.place.seen : rows[0]!.row.id;
  const session = new ListSession(key, query, order, { kind: 'id', id: top }, { keep: { rows, pivot: top } });
  return { session, place: new Place(top, prev.place.seen), note: null };
}

/** `useParts` for one feeder, with the runner's hand-over of rows, which the hook's view does not offer. */
function useFeeder(request: RowsRequest | null): { view: PartsView<RowsAcc>; take: Take } {
  const env = usePartsEnv();
  const [runner] = useState(
    () => new PartsRunner(rowsSpec, { transport: env.transport, cache: env.cache, ...(env.clock ? { clock: env.clock } : {}) }),
  );
  const key = request ? questionKey('rows', request) : null;
  const askCurrent = useEffectEvent(() => {
    if (request) runner.ask(request);
    else runner.clear();
  });
  useEffect(() => {
    askCurrent();
  }, [runner, key]);
  useEffect(() => () => runner.dispose(), [runner]);
  const raw = useSyncExternalStore(runner.subscribe, runner.getSnapshot, runner.getSnapshot);
  const view = useMemo<PartsView<RowsAcc>>(() => {
    // Between a change of question and the effect that asks it, the runner still holds the old one.
    const snap = raw.key === key ? raw : { ...raw, key, state: key === null ? ({ kind: 'idle' } as const) : ({ kind: 'loading' } as const), data: null, hasMore: false, covered: null, estimateMs: null, issues: [], searched: [] };
    return { ...snap, stop: () => runner.stop(), continue: () => runner.continue(), retry: () => runner.retry(), more: (n?: number) => runner.more(n) };
  }, [raw, key, runner]);
  const take = useCallback<Take>(() => runner.take(forgetRows), [runner]);
  return { view, take };
}

export function useListSession() {
  const query = useQuery();
  const [own, setOwn] = useOwnParams('list');
  const key = useMemo(() => `list:${stableStringify({ query, order: own.order })}`, [query, own.order]);
  const [restartAt, setRestartAt] = useState<Start | null>(null);
  const [opened, setOpened] = useState<Opened>(() => {
    const start = parseAnchor(own.anchor);
    return open(key, query, own.order, start ?? END, own.anchor, start ? null : UNREADABLE);
  });

  // Derived during render, so that rows of an older question are never drawn.
  let current = opened;
  const external = opened.place.isExternal(own.anchor);
  if (opened.session.key !== key || external || restartAt) {
    let next: Opened;
    if (restartAt) next = open(key, query, own.order, restartAt, own.anchor, null);
    else if (external) {
      const parsed = parseAnchor(own.anchor);
      next = open(key, query, own.order, parsed ?? END, own.anchor, parsed ? null : UNREADABLE);
    } else {
      const kept = keepFor(opened, key, query, own.order);
      if (kept) next = kept;
      else {
        next = open(key, query, own.order, END, own.anchor, null);
        const previous = previousOf(opened, query, own.order);
        if (previous) next.previous = previous;
      }
    }
    current = next;
    setOpened(next);
    if (restartAt) setRestartAt(null);
  }
  const { session, place } = current;

  // The address follows the place the session opened at.
  useEffect(() => {
    if (own.anchor !== place.seen) {
      const v = place.seen;
      place.wrote(v);
      setOwn({ anchor: v });
    }
    // Only when a session opens; later writes go through `writeAnchor`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session]);

  const version = useSyncExternalStore(session.subscribe, session.getVersion, session.getVersion);
  const top = useFeeder(session.request('top'));
  const bottom = useFeeder(session.request('bottom'));

  useEffect(() => {
    session.consume('bottom', bottom.view, bottom.take);
    session.consume('top', top.view, top.take);
  }, [session, top, bottom, version]);

  // What the answers say about the query, for the query bar's chips: both walks' searched keys, a refusal.
  const failed = bottom.view.state.kind === 'failed' ? bottom.view : top.view.state.kind === 'failed' ? top.view : bottom.view;
  const searched = useMemo(() => [...new Set([...bottom.view.searched, ...top.view.searched])], [bottom.view.searched, top.view.searched]);
  usePublishOutcome('list', session.query, { state: failed.state, searched });

  // A refresh that moved only the window and failed at once keeps showing the rows held before, marked.
  const previous = current.previous;
  const stale = previous && session.window.size === 0 && bottom.view.state.kind === 'failed' ? { asOf: previous.asOf, message: bottom.view.state.message } : null;
  const rows = stale && previous ? previous.rows : session.window.rows;

  // Shares what the list holds, in page order; only when the rows change, never on scroll.
  useEffect(() => {
    rowsStore().publish(session.key, rows as LoadedRow[]);
  }, [session, rows]);
  useEffect(
    () => () => {
      rowsStore().clear();
      rowsStore().setHovered(null);
    },
    [],
  );

  const writeAnchor = useCallback(
    (anchor: string | null) => {
      if (anchor === place.seen) return;
      place.wrote(anchor);
      setOwn({ anchor });
    },
    [place, setOwn],
  );
  const restart = useCallback((start: Start) => setRestartAt(start), []);

  return {
    session,
    version,
    top: top.view,
    bottom: bottom.view,
    note: current.note,
    /** The rows shown: the session's, or the previous question's while a refresh failed (`stale`). */
    rows,
    stale,
    order: own.order,
    view: own.view,
    cols: own.cols,
    /** Keeps `anchor` where the user is, replacing the history step. */
    writeAnchor,
    /** Opens afresh at a place, also when the address already says that place. */
    restart,
    setOwn,
  };
}
