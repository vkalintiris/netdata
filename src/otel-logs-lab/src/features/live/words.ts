// The words of live mode (design 3.8): the control, its status, "N new lines" and the cost of the present.

import { num } from '../../lib/coverage';
import { MARGIN_S, type LiveSnapshot } from './poller';

/** Why live is not possible, or `null` when it is. */
export type NotLive = 'absolute' | 'oldest' | null;

export function notLiveWords(reason: Exclude<NotLive, null>): string {
  return reason === 'absolute' ? 'Not live: the range is fixed' : 'Not live: oldest first';
}

const secs = (ms: number) => `${Math.max(1, Math.round(ms / 1000))} s`;

/** The tooltip of the control. */
export function controlTitle(live: boolean): string {
  const late = `Lines that arrive more than ${MARGIN_S / 60} minute late show after a refresh.`;
  return live ? `Following new lines. Click or press P to pause. ${late}` : `Paused. Click or press P to follow new lines again. ${late}`;
}

/** The status next to the control while live; `chartAsOf` is the time the chart's range was resolved. */
export function statusWords(s: LiveSnapshot, chartAsOf: string): string {
  switch (s.phase) {
    case 'off':
      return '';
    case 'starting':
      return 'waiting for the newest lines';
    case 'hidden':
      return 'stopped while the tab is hidden';
    case 'busy':
      return 'the plugin is busy; asking again';
    case 'retrying':
      return `a poll failed (${s.message ?? 'unknown failure'}); trying again`;
    case 'failing':
      return `polls fail (${s.message ?? 'unknown failure'}); trying every ${secs(s.intervalMs)}`;
    case 'behind':
      return 'too many new lines to follow';
    case 'waiting':
    case 'polling': {
      const slow = s.intervalMs > 2000 ? ` (5 × the last answer)` : '';
      return `new lines every ${secs(s.intervalMs)}${slow} · chart as of ${chartAsOf}`;
    }
  }
}

/** The button for rows that wait, or `null` when nothing waits. */
export function newLinesWords(s: Pick<LiveSnapshot, 'buffered' | 'many'>): string | null {
  if (s.many) return 'many new lines: jump to newest';
  if (s.buffered === 0) return null;
  return `${num(s.buffered)} new ${s.buffered === 1 ? 'line' : 'lines'}`;
}

/** The polite announcement of rows that arrived (3.10). */
export function announceWords(n: number): string {
  return n === 0 ? '' : `${num(n)} new ${n === 1 ? 'line' : 'lines'}`;
}

export const COST_WORDS = 'Following all services reads the newest records of every stream on each poll; a condition on services makes it lighter.';
