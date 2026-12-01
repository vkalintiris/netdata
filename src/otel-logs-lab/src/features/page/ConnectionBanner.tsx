// One message for the page when the agent cannot be reached or its answers are not understood (design 3.9).
// Each part still shows its own state; this says what concerns them all, once, with a retry of everything.

import { useSyncExternalStore } from 'react';
import { addressStore, useAddress } from '../../state/store';
import { formatSeconds } from '../../lib/time';
import { connectionMonitor, isTroubled, troubleWords, type Trouble } from './connection';

const btn = 'rounded border border-line px-1.5 py-0.5';

/**
 * Asks everything again. The foundation has no page-wide retry; a relative range resolved anew is a new
 * question for every part. Otherwise (a fixed range, or the same second) the page reloads: the address is
 * the whole state, so nothing the user chose is lost.
 */
export function retryEverything(reload: () => void = () => window.location.reload()): 'refreshed' | 'reloaded' {
  connectionMonitor().retryAll();
  const s = addressStore();
  const before = s.get().window;
  if (s.get().address.range.kind === 'relative') {
    s.refresh();
    const after = s.get().window;
    if (after.after !== before.after || after.before !== before.before) return 'refreshed';
  }
  reload();
  return 'reloaded';
}

function since(t: Trouble, zone: 'local' | 'utc'): string {
  const calls = t.calls === 1 ? 'one call' : `${t.calls} calls`;
  return `Since ${formatSeconds(Math.floor(t.since / 1000), zone)} (${calls}).`;
}

export function ConnectionBanner() {
  const m = connectionMonitor();
  const state = useSyncExternalStore(m.subscribe, m.get, m.get);
  const { zone } = useAddress();
  if (!isTroubled(state)) return null;
  const troubles: Trouble[] = state.reach ? [state.reach] : [];
  // A broken connection explains failed parts better than drift seen before it.
  if (!state.reach) troubles.push(...state.understanding);
  return (
    <div
      role="alert"
      className="flex basis-full flex-wrap items-center gap-2 rounded border border-red-600 bg-red-50 px-2 py-1 text-xs text-red-900 dark:bg-red-950 dark:text-red-100"
      data-testid="connection"
      data-kind={troubles[0]!.failure.kind}
    >
      {troubles.map((t, i) => {
        const w = troubleWords(t.failure);
        return (
          <span key={i}>
            <strong>{w.title}</strong> {w.hint} {since(t, zone)}
          </span>
        );
      })}
      <span className="text-red-800 dark:text-red-200">Parts try again by themselves a few times, waiting longer each time.</span>
      <button type="button" className={btn} onClick={() => retryEverything()} data-testid="connection-retry">
        Retry everything
      </button>
    </div>
  );
}
