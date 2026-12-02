// The words of live mode (design 3.8): the control, the line at the list's top, and the explanation behind
// the info mark.

import { num } from '../../lib/coverage';
import { PAGE_ROWS, type LiveSnapshot } from './poller';

/** Why live is not possible, or `null` when it is. */
export type NotLive = 'absolute' | 'oldest' | null;

export function notLiveWords(reason: Exclude<NotLive, null>): string {
  return reason === 'absolute' ? 'Not live: the range is fixed' : 'Not live: oldest first';
}

export const NOT_LIVE_HELP = 'Live follows new lines when the range ends now (for example "Last 15 minutes") and the newest lines come first.';

/** A failure's message as a sentence of its own. */
const sentence = (m: string | null) => {
  const t = (m ?? 'Unknown failure').trim();
  return /[.!?]$/.test(t) ? t : `${t}.`;
};

const secs = (ms: number) => `${Math.max(1, Math.round(ms / 1000))} s`;

/** What live follows: the list's lines, or only the counts where no list is shown (the services view). */
export type Follows = 'lines' | 'counts';

/** The control's name for screen readers and its tooltip. */
export function controlLabel(live: boolean, follows: Follows = 'lines'): string {
  if (follows === 'counts') return live ? 'Live: the counts follow new records. Press to pause (P).' : 'Paused. Press to count new records again (P).';
  return live ? 'Live: following new lines. Press to pause (P).' : 'Paused. Press to follow new lines again (P).';
}

/** The explanation behind the info mark next to the control, in a user's words. */
export function helpWords(unfiltered: boolean, follows: Follows = 'lines'): string[] {
  const out =
    follows === 'counts'
      ? [
          'While live, the records and errors of each service are counted again every few seconds, up to now.',
          'A record that reaches the agent more than a minute after its own time is not counted while live; "Refresh" counts it.',
        ]
      : [
          'While live, new lines appear in the list every few seconds and the chart moves with them. Reading older lines does not stop it.',
          'A line that reaches the agent more than a minute after its own time is not added while live; "Refresh" shows it.',
        ];
  if (unfiltered)
    out.push('Following every service makes the agent read the newest lines of all services at each update. A filter on one or a few services makes each update lighter.');
  return out;
}

/** "about 1,200 lines a second" */
export function rateWords(rate: number | null): string {
  if (rate === null) return 'many lines a second';
  const r = rate >= 10 ? Math.round(rate / 10) * 10 : Math.max(1, Math.round(rate));
  return `about ${num(r)} ${r === 1 ? 'line' : 'lines'} a second`;
}

export interface TopLineWords {
  text: string;
  failed?: boolean;
  action?: 'show' | 'retry';
}

/**
 * The line at the list's top while live: it always says something, so that a reader of older lines sees the
 * feed is alive. `asOf` formats a page-clock time.
 */
export function topLineWords(s: LiveSnapshot, asOf: (ms: number) => string, filtered = false): TopLineWords | null {
  switch (s.phase) {
    case 'off':
    case 'hidden':
      return null;
    case 'busy':
      return { text: 'Live: the plugin is busy; asking again' };
    case 'retrying':
      return { text: `Live: an update failed. ${sentence(s.message)} Trying again.`, failed: true };
    case 'refused':
      return { text: 'Live: waiting, because the agent refuses the query (the query bar says why).', failed: true };
    case 'failing':
      return { text: `Live: updates fail. ${sentence(s.message)} Trying every ${secs(s.intervalMs)}.`, failed: true, action: 'retry' };
    default:
      break;
  }
  if (s.notice) return { text: s.notice };
  const lines = newLinesWords(s.waiting);
  if (s.mode === 'head') {
    const text = `${rateWords(s.rate)}: showing the newest ${num(PAGE_ROWS)} at each update; ${filtered ? 'a narrower filter' : 'add a filter to'} follow${filtered ? 's' : ''} every line`;
    // Each update fetches only a page, so a count of new lines would count pages, not lines (seen on `qp`).
    return s.waiting > 0 ? { text: `Newer lines arrived · ${text}`, action: 'show' } : { text };
  }
  if (lines) return { text: lines, action: 'show' };
  if (s.upToDateAt === null) return { text: 'Live: waiting for the newest lines' };
  // On a node where nothing is being written, "up to date" alone reads as if lines were arriving (L3a).
  if (s.delivered === 0) return { text: `Up to date as of ${asOf(s.upToDateAt)} · no new lines yet` };
  return { text: `Up to date as of ${asOf(s.upToDateAt)}` };
}

export function newLinesWords(n: number): string | null {
  return n === 0 ? null : `${num(n)} new ${n === 1 ? 'line' : 'lines'}`;
}

/**
 * The polite announcement of rows that arrived (3.10). In high-rate mode each update brings only the newest
 * page, so a count of its rows would count pages, not lines (it read "500 new lines" at every update, L3d-b):
 * the mode is said once instead, in the words of the list's top line, and not again while it lasts.
 */
export function announceWords(n: number, mode: LiveSnapshot['mode'] = 'all'): string {
  if (mode === 'head') return `Many new lines: showing the newest ${num(PAGE_ROWS)} at each update`;
  return n === 0 ? '' : `${num(n)} new ${n === 1 ? 'line' : 'lines'}`;
}
