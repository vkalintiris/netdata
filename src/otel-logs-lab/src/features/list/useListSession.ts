// The list's session for the current question, with its two feeders asked through `parts` (design 3.5,
// 3.9). A new session starts when the question changes (query, range or order), when the address's anchor
// is changed by someone else (a link, back and forward, "go to time"), or when the list itself asks.
//
// The list keeps `anchor` current while the user scrolls. A question changed by the user therefore finds the
// list's own last anchor in the address: that one is not followed, and the list returns to the end where its
// order starts (3.9). An anchor the list did not write is followed.

import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { ApiError } from '../../api/client';
import { rowsSpec, stableStringify } from '../../api/parts';
import { useParts, useTransport } from '../../api/useParts';
import { isBusy, isGone } from '../../api/wire';
import { useQuery } from '../../state/query';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { useOwnParams } from '../../state/store';
import { END, formatAnchor, parseAnchor, type Start } from './anchor';
import { ListSession, type Order } from './session';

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
}

function open(key: string, query: ListSession['query'], order: Order, start: Start, before: string | null, note: string | null): Opened {
  return { session: new ListSession(key, query, order, start), place: new Place(formatAnchor(start), before), note };
}

export function useListSession() {
  const query = useQuery();
  const [own, setOwn] = useOwnParams('list');
  const transport = useTransport();
  const key = useMemo(() => `list:${stableStringify({ query, order: own.order })}`, [query, own.order]);
  const [restartAt, setRestartAt] = useState<Start | null>(null);
  const [opened, setOpened] = useState<Opened>(() => {
    const start = parseAnchor(own.anchor);
    return open(key, query, own.order, start ?? END, own.anchor, start ? null : 'The place in the link could not be read; the list opens at its start.');
  });

  // Derived during render, so that rows of an older question are never drawn.
  let current = opened;
  const external = opened.place.isExternal(own.anchor);
  if (opened.session.key !== key || external || restartAt) {
    let start: Start = END;
    let note: string | null = null;
    if (restartAt) start = restartAt;
    else if (external) {
      const parsed = parseAnchor(own.anchor);
      start = parsed ?? END;
      if (!parsed) note = 'The place in the link could not be read; the list opens at its start.';
    }
    current = open(key, query, own.order, start, own.anchor, note);
    setOpened(current);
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

  // The middle of a list opened at a row is that row.
  useEffect(() => {
    if (session.start.kind !== 'id') return;
    const ctrl = new AbortController();
    transport('record', { op: 'record', id: session.start.id }, ctrl.signal).then(
      (a) => {
        if (isBusy(a)) session.seedRecord({ kind: 'failed', message: 'the plugin is busy' });
        else if (isGone(a)) session.seedRecord({ kind: 'gone' });
        else session.seedRecord({ kind: 'found', row: { row: a.record, resource: a.resource, scope: a.scope } });
      },
      (e: unknown) => {
        if (!ctrl.signal.aborted) session.seedRecord({ kind: 'failed', message: e instanceof ApiError ? e.message : String(e) });
      },
    );
    return () => ctrl.abort();
  }, [session, transport]);

  const version = useSyncExternalStore(session.subscribe, session.getVersion, session.getVersion);
  const top = useParts(rowsSpec, session.request('top'));
  const bottom = useParts(rowsSpec, session.request('bottom'));

  useEffect(() => {
    session.consume('bottom', bottom);
    session.consume('top', top);
  }, [session, top, bottom, version]);

  // Shares what the list holds, in page order; only when the rows change, never on scroll.
  const rows = session.window.rows;
  useEffect(() => {
    rowsStore().publish(session.key, rows as LoadedRow[]);
  }, [session, rows]);
  useEffect(() => () => rowsStore().clear(), []);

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
    top,
    bottom,
    note: current.note,
    order: own.order,
    view: own.view,
    cols: own.cols,
    /** Keeps `anchor` where the user is, replacing the history step. */
    writeAnchor,
    restart,
    setOwn,
  };
}
