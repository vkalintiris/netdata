// What the list says at each end while rows load (design 3.5, 3.9): a rare search's progress with stop and
// continue, busy, failed, the end of the range, rows let go. And the issues of what was loaded.

import type { PartState } from '../../api/parts';
import type { Direction, Issue, Window } from '../../api/wire';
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
}

const n = (x: number) => x.toLocaleString('en-US');

export function duration(ms: number): string {
  if (ms < 1500) return '1 s';
  if (ms < 90_000) return `${Math.round(ms / 1000)} s`;
  if (ms < 90 * 60_000) return `${Math.round(ms / 60_000)} min`;
  return `${Math.round(ms / 3_600_000)} h`;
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
  const searched = reached ? `searched ${back ? 'back' : 'forward'} to ${reached}, ${n(p.found)} found` : null;
  const left = p.estimateMs !== null ? `; about ${duration(p.estimateMs)} left` : '';
  switch (s.kind) {
    case 'idle':
      return null;
    case 'loading':
      return { words: 'Loading…', action: 'stop', failed: false };
    case 'busy':
      return { words: `Waiting: the plugin is busy (attempt ${s.attempt})`, action: 'stop', failed: false };
    case 'failed':
      return { words: `Could not load more rows: ${s.message}`, action: 'retry', failed: true };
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

/** The issues of the loaded parts in words (rule 5: nothing is silent). */
export function issueWords(issues: readonly Issue[]): string | null {
  const out: string[] = [];
  for (const i of issues) {
    switch (i.kind) {
      case 'source_failed':
        out.push(`${n(i.files)} file${i.files === 1 ? '' : 's'} could not be read${i.detail ? ` (${i.detail})` : ''}`);
        break;
      case 'remote_unavailable':
        out.push(`${n(i.files)} file${i.files === 1 ? '' : 's'} in remote storage could not be fetched`);
        break;
      case 'uncounted':
        out.push(`${n(i.records)} records of ${i.key} could not be counted`);
        break;
      case 'budget':
        out.push(`a walk ended early${i.detail ? ` (${i.detail})` : ''}`);
        break;
    }
  }
  return out.length > 0 ? `Rows may be missing: ${out.join('; ')}.` : null;
}
