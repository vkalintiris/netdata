// The live control in the frame's `live` area (design 3.8): the state (live, paused, or why live is not
// possible) and an info mark with what live does and costs. What live says while it runs ("up to date as of
// …", "N new lines", the high-rate rule, failures) is the list's top line. The loop is `poller.ts`.

import { useEffect, useState, useSyncExternalStore } from 'react';
import { realClock } from '../../api/parts';
import { usePartsEnv } from '../../api/useParts';
import { Info } from '../../components/Info';
import { Tooltip } from '../../components/ui/Tooltip';
import { formatSeconds } from '../../lib/time';
import { useNarrow } from '../../state/frame';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { liveFreeze } from '../../state/live';
import { useQuery } from '../../state/query';
import { useStatsCoordinator } from '../../state/stats';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { listHandle, type TopLine } from '../list';
import { hasServiceCondition, pageList } from './adapters';
import { LivePoller, type LiveSnapshot } from './poller';
import { announceWords, controlLabel, helpWords, NOT_LIVE_HELP, notLiveWords, topLineWords, type Follows, type NotLive } from './words';

const button = 'inline-flex items-center gap-1 rounded border border-line px-2 py-0.5 whitespace-nowrap';

const LIVE_KEYS: readonly Shortcut[] = [{ keys: ['p'], label: 'Pause or follow live', scope: 'page' }];

/** P toggles pause, except while typing or with a modifier held. */
export function isPauseKey(e: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'defaultPrevented' | 'target'>): boolean {
  if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return false;
  if (e.key !== 'p' && e.key !== 'P') return false;
  const t = e.target as HTMLElement | null;
  if (!t || typeof t.closest !== 'function') return true;
  return !t.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"], [role="combobox"], [role="menu"], [role="dialog"]');
}

/** The list's top line from live's state; the actions are bound by the caller. */
export function topLineOf(s: LiveSnapshot, asOf: (ms: number) => string, show: () => void, retry: () => void, filtered = false): TopLine | null {
  const w = topLineWords(s, asOf, filtered);
  if (!w) return null;
  const line: TopLine = { text: w.text };
  if (w.failed) line.failed = true;
  if (w.action === 'show') line.action = { label: 'Show', run: show };
  if (w.action === 'retry') line.action = { label: 'Retry now', run: retry };
  return line;
}

export function LiveControl() {
  const { address, window: w } = useAddressState();
  const [own, setOwn] = useOwnParams('live');
  const query = useQuery();
  const env = usePartsEnv();
  const coordinator = useStatsCoordinator();
  const narrow = useNarrow();
  const notLive: NotLive = address.range.kind !== 'relative' ? 'absolute' : address.order !== 'newest' ? 'oldest' : null;
  const live = notLive === null && !own.paused;
  const rangeSeconds = w.before - w.after;
  const zone = address.zone;
  const filtered = query.where.length > 0 || (query.text?.value ?? '') !== '';

  const [poller] = useState(
    () =>
      new LivePoller({
        transport: env.transport,
        clock: env.clock ?? realClock,
        wallNow: () => addressStore().now(),
        list: pageList,
        refreshHead: (from, to, range) => coordinator.refreshHead(from, to, range),
        jumpToNow: () => addressStore().refresh(),
      }),
  );
  const snap = useSyncExternalStore(poller.subscribe, poller.getSnapshot, poller.getSnapshot);

  // Declared before the switch below, so the poller has its question when it starts.
  useEffect(() => poller.setQuestion({ query, rangeSeconds }), [poller, query, rangeSeconds]);
  useEffect(() => {
    if (!live) return;
    poller.setEnabled(true);
    liveFreeze.set(addressStore().now());
    return () => {
      poller.setEnabled(false);
      liveFreeze.set(null);
    };
  }, [poller, live]);
  useEffect(() => {
    const sync = () => poller.setHidden(document.visibilityState === 'hidden');
    sync();
    document.addEventListener('visibilitychange', sync);
    return () => document.removeEventListener('visibilitychange', sync);
  }, [poller]);
  useEffect(() => () => poller.dispose(), [poller]);

  // The list's top line follows live's state while live, and is given back when live stops.
  const line = live ? topLineOf(snap, (ms) => formatSeconds(Math.floor(ms / 1000), zone, { date: false }), () => poller.showNew(), () => poller.retryNow(), filtered) : null;
  const lineKey = line ? `${line.text}|${line.failed ? 1 : 0}|${line.action?.label ?? ''}` : '';
  useEffect(() => {
    listHandle.setTopLine(line);
    // Only when what it says changes; the actions are bound to the same poller.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lineKey]);
  useEffect(() => () => listHandle.setTopLine(null), []);

  useShortcuts(LIVE_KEYS);
  useEffect(() => {
    if (notLive !== null) return;
    const onKey = (e: KeyboardEvent) => {
      if (!isPauseKey(e)) return;
      e.preventDefault();
      setOwn({ paused: !addressStore().get().address.paused });
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [notLive, setOwn]);

  return (
    <LiveView
      notLive={notLive}
      live={live}
      narrow={narrow}
      lastNew={snap.lastNew}
      mode={snap.mode}
      unfiltered={!hasServiceCondition(address.w)}
      follows={address.main === 'services' ? 'counts' : 'lines'}
      onToggle={() => setOwn({ paused: !own.paused })}
    />
  );
}

export interface LiveViewProps {
  notLive: NotLive;
  live: boolean;
  narrow: boolean;
  lastNew: number;
  /** High-rate mode announces itself once, not a count per update. */
  mode?: LiveSnapshot['mode'];
  unfiltered: boolean;
  /** The services view shows no list: live follows only its counts. */
  follows?: Follows;
  onToggle(): void;
}

/** What is drawn, from plain inputs. On a narrow window the state is a mark with its words for screen readers. */
export function LiveView({ notLive, live, narrow, lastNew, mode = 'all', unfiltered, follows = 'lines', onToggle }: LiveViewProps) {
  if (notLive !== null)
    return (
      <span className="inline-flex items-center gap-1 text-xs text-muted" data-testid="live-off">
        <span aria-hidden className="inline-block h-2 w-2 rounded-full border border-current" />
        <span className={narrow ? 'sr-only' : ''}>{notLiveWords(notLive)}</span>
        <Info label="About live">{NOT_LIVE_HELP}</Info>
      </span>
    );
  return (
    <span className="inline-flex items-center gap-1.5" role="group" aria-label="Live" data-testid="live">
      <Tooltip content={controlLabel(live, follows)}>
        <button type="button" className={button} aria-pressed={live} aria-label={controlLabel(live, follows)} aria-keyshortcuts="P" onClick={onToggle} data-testid="live-toggle">
          {live ? <span aria-hidden className="inline-block h-2 w-2 rounded-full bg-accent" /> : <span aria-hidden>||</span>}
          <span className={narrow ? 'sr-only' : ''} data-testid="live-word">
            {live ? 'Live' : 'Paused'}
          </span>
        </button>
      </Tooltip>
      <Info label="About live">
        {helpWords(unfiltered, follows).map((p) => (
          <p key={p} className="mb-1 last:mb-0">
            {p}
          </p>
        ))}
      </Info>
      <span className="sr-only" aria-live="polite" data-testid="live-announce">
        {live ? announceWords(lastNew, mode) : ''}
      </span>
    </span>
  );
}
