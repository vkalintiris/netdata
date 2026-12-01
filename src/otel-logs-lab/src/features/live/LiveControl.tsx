// The live control in the bar (design 3.8): the state (live, paused, or why live is not possible), the
// "N new lines" button, notices, and the cost of following every service. The loop is `poller.ts`.

import { useEffect, useState, useSyncExternalStore } from 'react';
import { realClock } from '../../api/parts';
import { usePartsEnv } from '../../api/useParts';
import { Tooltip } from '../../components/ui/Tooltip';
import { formatSeconds } from '../../lib/time';
import { useQuery } from '../../state/query';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { freezeFields, hasServiceCondition, pageList } from './adapters';
import { LivePoller, type LiveSnapshot } from './poller';
import { announceWords, controlTitle, COST_WORDS, newLinesWords, notLiveWords, statusWords, type NotLive } from './words';

const button = 'rounded border border-line px-2 py-0.5 whitespace-nowrap';

/** P toggles pause, except while typing or with a modifier held. */
export function isPauseKey(e: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'defaultPrevented' | 'target'>): boolean {
  if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return false;
  if (e.key !== 'p' && e.key !== 'P') return false;
  const t = e.target as HTMLElement | null;
  if (!t || typeof t.closest !== 'function') return true;
  return !t.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"], [role="combobox"], [role="menu"], [role="dialog"]');
}

export function LiveControl() {
  const { address, window: w, resolvedAt } = useAddressState();
  const [own, setOwn] = useOwnParams('live');
  const query = useQuery();
  const env = usePartsEnv();
  const notLive: NotLive = address.range.kind !== 'relative' ? 'absolute' : address.order !== 'newest' ? 'oldest' : null;
  const live = notLive === null && !own.paused;
  const rangeSeconds = w.before - w.after;

  const [poller] = useState(
    () =>
      new LivePoller({
        transport: env.transport,
        clock: env.clock ?? realClock,
        wallNow: () => addressStore().now(),
        list: pageList,
        jumpToNow: () => addressStore().refresh(),
      }),
  );
  const snap = useSyncExternalStore(poller.subscribe, poller.getSnapshot, poller.getSnapshot);

  // Declared before the switch below, so the poller has its question when it starts.
  useEffect(() => poller.setQuestion({ query, rangeSeconds, resolvedAt }), [poller, query, rangeSeconds, resolvedAt]);
  useEffect(() => {
    if (!live) return;
    poller.setEnabled(true);
    freezeFields(addressStore().now());
    return () => {
      poller.setEnabled(false);
      freezeFields(null);
    };
  }, [poller, live]);
  useEffect(() => {
    const sync = () => poller.setHidden(document.visibilityState === 'hidden');
    sync();
    document.addEventListener('visibilitychange', sync);
    return () => document.removeEventListener('visibilitychange', sync);
  }, [poller]);
  useEffect(() => () => poller.dispose(), [poller]);

  const toggle = () => setOwn({ paused: !own.paused });
  useEffect(() => {
    if (notLive !== null) return;
    const onKey = (e: KeyboardEvent) => {
      if (!isPauseKey(e)) return;
      e.preventDefault();
      setOwn({ paused: !own.paused });
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [notLive, own.paused, setOwn]);

  return (
    <LiveView
      notLive={notLive}
      live={live}
      snap={snap}
      chartAsOf={formatSeconds(Math.floor(resolvedAt / 1000), address.zone, { date: false })}
      showCost={live && !hasServiceCondition(address.w)}
      onToggle={toggle}
      onShowNew={() => poller.showNew()}
    />
  );
}

export interface LiveViewProps {
  notLive: NotLive;
  live: boolean;
  snap: LiveSnapshot;
  chartAsOf: string;
  showCost: boolean;
  onToggle(): void;
  onShowNew(): void;
}

/** What is drawn, from plain inputs. */
export function LiveView({ notLive, live, snap, chartAsOf, showCost, onToggle, onShowNew }: LiveViewProps) {
  const newLines = newLinesWords(snap);
  if (notLive !== null)
    return (
      <span className="text-xs text-muted" data-testid="live-off">
        {notLiveWords(notLive)}
      </span>
    );
  const status = live ? statusWords(snap, chartAsOf) : '';
  const trouble = snap.phase === 'failing' || snap.phase === 'retrying' || snap.phase === 'busy' || snap.phase === 'behind';
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2" role="group" aria-label="Live" data-testid="live">
      <Tooltip content={controlTitle(live)}>
        <button type="button" className={button} aria-pressed={live} aria-keyshortcuts="P" onClick={onToggle} data-testid="live-toggle">
          {live ? (
            <>
              <span aria-hidden className="mr-1 inline-block h-2 w-2 rounded-full bg-accent" />
              Live
            </>
          ) : (
            <>
              <span aria-hidden className="mr-1">
                ||
              </span>
              Paused
            </>
          )}
        </button>
      </Tooltip>
      {status ? (
        <span className={`text-xs ${trouble ? 'font-medium' : 'text-muted'}`} data-testid="live-status" data-phase={snap.phase}>
          {status}
        </span>
      ) : null}
      {newLines ? (
        <button type="button" className={`${button} font-medium`} onClick={onShowNew} data-testid="live-new">
          {newLines}
        </button>
      ) : null}
      {snap.notice ? (
        <span className="text-xs" role="status" data-testid="live-notice">
          {snap.notice}
        </span>
      ) : null}
      {showCost ? (
        <span className="text-xs text-muted" data-testid="live-cost">
          {COST_WORDS}
        </span>
      ) : null}
      <span className="sr-only" aria-live="polite" data-testid="live-announce">
        {live ? announceWords(snap.lastNew) : ''}
      </span>
    </div>
  );
}
