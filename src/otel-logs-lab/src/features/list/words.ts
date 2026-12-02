// What the list says at each end while rows load (design 3.5, 3.9): a rare search's progress with stop and
// continue, busy, failed, the end of the range, rows let go.

import type { PartState } from '../../api/parts';
import type { Direction, Window } from '../../api/wire';
import { refusalWords } from '../../components/refusal';
import { leftWords, num, pauseWords } from '../../lib/coverage';
import { formatNanos, formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { precisionOf } from './anchor';
import type { Outside } from './useListSession';

export type EdgeAction = 'stop' | 'continue' | 'retry';

export interface EdgeWords {
  words: string;
  action: EdgeAction | null;
  /** Shown as a warning, and said once to screen readers. */
  failed: boolean;
}

export interface EdgeInput {
  /** The side has a question in flight or resting. */
  requested: boolean;
  state: PartState;
  hasMore: boolean;
  direction: Direction;
  covered: Window | null;
  /** The query's window, for the end of the range. */
  window: Window;
  found: number;
  estimateMs: number | null;
  ends: boolean;
  trimmed: boolean;
  zone: Zone;
  /** The list holds no rows yet. */
  empty?: boolean;
  /** The time of the row held at this end (nanoseconds as text), for an end that live mode moved on. */
  edgeT?: string | null;
}

/** The note for a place the list dropped because it lies outside the range. */
export function outsideWords(note: Outside, order: 'newest' | 'oldest', zone: Zone): string {
  const end = `the list shows the range from its ${order} end.`;
  if (!note.at) return `The list's place is outside the range: ${end}`;
  const { ns, place } = note.at;
  const at = `${formatNanos(ns, zone, { precision: precisionOf(ns) })} ${zoneLabel(zone, Number(ns / 1_000_000n))}`;
  return `The list's place, ${at}, is ${place === 'before' ? 'before the start' : 'after the end'} of the range: ${end}`;
}

/** A second of the window in the zone of display, with the date when the window is longer than a day. */
export function instant(s: number, w: Window, zone: Zone): string {
  const date = w.before - w.after > 86_400;
  return `${formatSeconds(s, zone, { date })} ${zoneLabel(zone, s * 1000)}`;
}

export function edgeWords(p: EdgeInput): EdgeWords | null {
  const s = p.state;
  const back = p.direction === 'backward';
  if (p.ends) {
    // Live mode adds rows newer than the question's end: the end then is the newest row held.
    if (!back && p.edgeT && BigInt(p.edgeT) >= BigInt(p.window.before) * 1_000_000_000n) {
      const s = Number(BigInt(p.edgeT) / 1_000_000_000n);
      return { words: `Newest lines loaded: up to ${instant(s, p.window, p.zone)}`, action: null, failed: false };
    }
    const at = back ? p.window.after : p.window.before;
    return { words: `${back ? 'Oldest' : 'Newest'} end of the range (${instant(at, p.window, p.zone)})`, action: null, failed: false };
  }
  if (!p.requested) return p.trimmed ? { words: 'Rows here were let go; they load again as you scroll.', action: null, failed: false } : null;
  const reached = p.covered ? instant(back ? p.covered.after : p.covered.before, p.window, p.zone) : null;
  const searched = reached ? `searched ${back ? 'back' : 'forward'} to ${reached}, ${num(p.found)} found` : null;
  // The list's walk may start in the middle of the range, so it says how far back it got rather than
  // "the newest 12 of 90 days"; the time left is the page's one wording.
  const left = p.estimateMs !== null ? `; ${leftWords(p.estimateMs)}` : '';
  switch (s.kind) {
    case 'idle':
      return null;
    case 'loading':
      return { words: 'Loading…', action: 'stop', failed: false };
    case 'busy':
      return { words: `Waiting: the plugin is busy (attempt ${s.attempt})`, action: 'stop', failed: false };
    case 'failed':
      // A refusal is the query's, not the connection's: the query bar marks the condition with the plugin's
      // message, and asking again cannot pass (L3a: the raw regex compiler text showed here).
      if (s.failure.kind === 'rejected')
        return { words: `No rows: the agent refused the query. ${refusalWords(s.failure.error.code)}`, action: null, failed: true };
      return { words: `Could not load ${p.empty ? 'rows' : 'more rows'}: ${s.message}`, action: 'retry', failed: true };
    case 'counting':
      if (s.waiting === 'budget')
        return { words: `${searched ? `S${searched.slice(1)}` : 'Searched'}; ${pauseWords('searched')}${left}`, action: 'continue', failed: false };
      if (s.waiting === 'stopped') return { words: `Stopped: ${searched ?? 'searched'}${left}`, action: 'continue', failed: false };
      return { words: `${searched ? `S${searched.slice(1)}` : 'Searching'}${left}`, action: 'stop', failed: false };
    case 'complete':
    case 'incomplete':
      // More loads as the view nears this end; the end of the range is `ends`.
      return null;
  }
}
