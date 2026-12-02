// The list's session for the current question, with its two feeders (design 3.5, 3.9). A new session
// starts when the question changes (query, range or order), when the address's anchor is changed by someone
// else (a link, back and forward, `openListAt` from the chart or "go to time"), or when the list itself asks.
//
// The list keeps `anchor` current while the user scrolls. A question changed by the user (its conditions,
// text or range) keeps the place: the address store turns the anchor into its time, or drops it when the new
// range does not hold it, and the list opens there. A window that only moved (Refresh, live) returns to the
// end where the order starts (3.9). A zoom (the same conditions and order, a range inside the old one) keeps
// the rows that fall in the new range, and the row at the top of the view.

import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { forgetRows, rowsSpec, stableStringify, type RowsAcc } from '../../api/parts';
import { useParts, type PartsView } from '../../api/useParts';
import type { Query, RowsRequest } from '../../api/wire';
import { usePublishOutcome } from '../../state/outcome';
import { useQuery } from '../../state/query';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { searchRests, useListGoesFirst } from '../../state/stats';
import { useAddressParam, useOwnParams } from '../../state/store';
import { encodeRange } from '../../state/address';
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

/**
 * A place the list dropped because it lies outside the range: by time (said with its time, and the range can
 * widen to it), or by row id (refused by the plugin; an id is opaque to the page, so no time).
 */
export type Outside = { kind: 'outside'; at?: { ns: bigint; place: 'before' | 'after' } };

interface Opened {
  session: ListSession;
  place: Place;
  /** Said once above the list: an anchor that could not be read, or a place outside the range. */
  note: string | Outside | null;
  /**
   * The rows of the question before, when only its window moved (a relative range resolved anew, as Refresh
   * and live do): shown until this question's first answer arrives, and marked as of their time if it fails.
   */
  previous?: { rows: readonly LoadedRow[]; asOf: number };
  /** The range parameter the session was opened under: a window moved under the same range is a refresh. */
  range: string;
}

const UNREADABLE = 'The place in the link could not be read; the list opens at its start.';

const OUTSIDE_ROW: Outside = { kind: 'outside' };

/** A place by time outside the query's window: the plugin would refuse it, and the list would stay empty. */
function outsideOf(start: Start, query: Query): Outside | null {
  if (start.kind !== 'time') return null;
  const ns = BigInt(start.ns);
  if (ns < BigInt(query.after) * 1_000_000_000n) return { kind: 'outside', at: { ns, place: 'before' } };
  if (ns >= BigInt(query.before) * 1_000_000_000n) return { kind: 'outside', at: { ns, place: 'after' } };
  return null;
}

/** The plugin refused the start: a row id outside the window (or no longer known). */
function refusesAnchor(st: PartsView<RowsAcc>['state']): boolean {
  return st.kind === 'failed' && st.failure.kind === 'rejected' && st.failure.error.code === 'invalid_anchor';
}

function open(key: string, query: Query, order: Order, start: Start, before: string | null, note: Opened['note'], range: string): Opened {
  // A place outside the range is dropped: the list opens at its usual end and says why.
  const outside = outsideOf(start, query);
  const at = outside ? END : start;
  return { session: new ListSession(key, query, order, at), place: new Place(formatAnchor(at), before), note: outside ?? note, range };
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

function keepFor(prev: Opened, key: string, query: Query, order: Order, range: string): Opened | null {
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
  return { session, place: new Place(top, prev.place.seen), note: null, range };
}

/** `useParts` for one feeder, with the hand-over of its rows to the window after each part. */
function useFeeder(request: RowsRequest | null): { view: PartsView<RowsAcc>; take: Take } {
  const view = useParts(rowsSpec, request);
  const take = useCallback<Take>(() => view.take?.(forgetRows) ?? null, [view]);
  return { view, take };
}

export function useListSession() {
  const query = useQuery();
  const [own, setOwn] = useOwnParams('list');
  const rangeParam = useAddressParam('range');
  const range = useMemo(() => encodeRange(rangeParam), [rangeParam]);
  const key = useMemo(() => `list:${stableStringify({ query, order: own.order })}`, [query, own.order]);
  const [restartAt, setRestartAt] = useState<Start | null>(null);
  const [restartNote, setRestartNote] = useState<Outside | null>(null);
  const [opened, setOpened] = useState<Opened>(() => {
    const start = parseAnchor(own.anchor);
    return open(key, query, own.order, start ?? END, own.anchor, start ? null : UNREADABLE, range);
  });

  // Derived during render, so that rows of an older question are never drawn.
  let current = opened;
  const external = opened.place.isExternal(own.anchor);
  if (opened.session.key !== key || external || restartAt) {
    let next: Opened;
    if (restartAt) next = open(key, query, own.order, restartAt, own.anchor, restartNote, range);
    else if (external) {
      const parsed = parseAnchor(own.anchor);
      next = open(key, query, own.order, parsed ?? END, own.anchor, parsed ? null : UNREADABLE, range);
    } else {
      const kept = keepFor(opened, key, query, own.order, range);
      // The user changed the question: the list stays at its place, which the address store kept or dropped.
      const changedByUser = own.order === opened.session.order && (range !== opened.range || !sameButWindow(opened.session, query, own.order));
      const at = changedByUser ? parseAnchor(own.anchor) : null;
      if (kept) next = kept;
      else if (at && at.kind !== 'end') next = open(key, query, own.order, at, own.anchor, null, range);
      else {
        next = open(key, query, own.order, END, own.anchor, null, range);
        const previous = previousOf(opened, query, own.order);
        if (previous) next.previous = previous;
      }
    }
    current = next;
    setOpened(next);
    if (restartAt) {
      setRestartAt(null);
      setRestartNote(null);
    }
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

  // A row id outside the window (a place the list saved while scrolling, after the relative range slid on):
  // the plugin refuses it, and the list starts again at its usual end.
  // Set during render (React re-renders at once); the restarted session starts at the end, which is never refused.
  const anchorRefused = session.start.kind === 'id' && (refusesAnchor(bottom.view.state) || refusesAnchor(top.view.state));
  if (anchorRefused && !restartAt) {
    setRestartNote(OUTSIDE_ROW);
    setRestartAt(END);
  }

  // What the answers say about the query, for the query bar's chips: both walks' searched keys, a refusal.
  const failed = bottom.view.state.kind === 'failed' ? bottom.view : top.view.state.kind === 'failed' ? top.view : bottom.view;
  const searched = useMemo(() => [...new Set([...bottom.view.searched, ...top.view.searched])], [bottom.view.searched, top.view.searched]);
  usePublishOutcome('list', session.query, { state: failed.state, searched });

  // With free text the counts wait for this search to rest (state/stats.ts, "the list goes first").
  const asking = [top.view.state, bottom.view.state].filter((st) => st.kind !== 'idle');
  useListGoesFirst(session.query, asking.length > 0 && asking.every(searchRests));

  // A refresh that moved only the window keeps showing the rows held before until its first answer arrives,
  // so the list never blanks; if that answer fails, they stay, marked as of their time.
  const previous = current.previous;
  const first = bottom.view.state.kind;
  const awaiting = !!previous && session.window.size === 0 && (first === 'idle' || first === 'loading' || first === 'busy');
  const stale = previous && session.window.size === 0 && bottom.view.state.kind === 'failed' ? { asOf: previous.asOf, message: bottom.view.state.message } : null;
  const rows = (stale || awaiting) && previous ? previous.rows : session.window.rows;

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
    /** The rows shown: the session's, or the previous question's while a refresh waits for its first answer or failed (`stale`). */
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
