// What the list says at each end while rows load (design 3.5, 3.9): a rare search's progress with stop and
// continue, busy, failed, the end of the range, rows let go. And the issues of what was loaded.

import type { PartState } from '../../api/parts';
import type { Direction, Issue, Window } from '../../api/wire';
import { issueWords as issueText, leftWords, num } from '../../lib/coverage';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';

export type EdgeAction = 'stop' | 'continue' | 'retry';

export interface EdgeWords {
  words: string;
  action: EdgeAction | null;
  /** Read out politely when it changes. */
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
      return { words: `Could not load ${p.empty ? 'rows' : 'more rows'}: ${s.message}`, action: 'retry', failed: true };
    case 'counting':
      if (s.waiting === 'budget')
        return { words: `Paused after 20 s of server time: ${searched ?? 'searched'}${left}`, action: 'continue', failed: false };
      if (s.waiting === 'stopped') return { words: `Stopped: ${searched ?? 'searched'}${left}`, action: 'continue', failed: false };
      return { words: `${searched ? `S${searched.slice(1)}` : 'Searching'}${left}`, action: 'stop', failed: false };
    case 'complete':
    case 'incomplete':
      // More loads as the view nears this end; the end of the range is `ends`.
      return null;
  }
}

/** The issues of the loaded parts in words (rule 5: nothing is silent), in the page's one wording. */
export function issueWords(issues: readonly Issue[]): string | null {
  const out: string[] = [];
  for (const i of issues) {
    const w = issueText(i);
    if (w) out.push(w);
  }
  return out.length > 0 ? `Rows may be missing: ${out.join('; ')}.` : null;
}
