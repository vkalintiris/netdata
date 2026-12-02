import { describe, expect, it } from 'vitest';
import type { PartState } from '../../api/parts';
import { edgeWords, type EdgeInput } from './words';

// 2026-11-30 12:00:00 UTC; a window of two hours before it.
const T = Date.UTC(2026, 10, 30, 12) / 1000;
const base: EdgeInput = {
  requested: true,
  state: { kind: 'complete' },
  hasMore: true,
  direction: 'backward',
  covered: { after: T - 2400, before: T },
  window: { after: T - 7200, before: T },
  found: 37,
  estimateMs: 120_000,
  ends: false,
  trimmed: false,
  zone: 'utc',
};

const cases: Record<string, { over: Partial<EdgeInput>; want: ReturnType<typeof edgeWords> }> = {
  'a rare search going on': {
    over: { state: { kind: 'counting', waiting: null } },
    want: { words: 'Searched back to 11:20:00 UTC, 37 found; about 2 min left', action: 'stop', failed: false },
  },
  'forward, without an estimate': {
    over: { state: { kind: 'counting', waiting: null }, direction: 'forward', covered: { after: T - 7200, before: T - 600 }, estimateMs: null },
    want: { words: 'Searched forward to 11:50:00 UTC, 37 found', action: 'stop', failed: false },
  },
  'the 20-second rule': {
    over: { state: { kind: 'counting', waiting: 'budget' } },
    want: { words: 'Searched back to 11:20:00 UTC, 37 found; paused after 20 s of work on the agent; Continue searches further; about 2 min left', action: 'continue', failed: false },
  },
  stopped: {
    over: { state: { kind: 'counting', waiting: 'stopped' }, estimateMs: null },
    want: { words: 'Stopped: searched back to 11:20:00 UTC, 37 found', action: 'continue', failed: false },
  },
  'a refused query: the words of its code, and no retry': {
    over: {
      state: { kind: 'failed', failure: { kind: 'rejected', error: { code: 'invalid_regex', message: 'regex parse error', at: '/query/where/0' } }, message: 'regex parse error', retryAt: null },
      empty: true,
    },
    want: { words: 'No rows: the agent refused the query. Not a valid regular expression.', action: null, failed: true },
  },
  busy: {
    over: { state: { kind: 'busy', attempt: 2, retryAt: 0 } },
    want: { words: 'Waiting: the plugin is busy (attempt 2)', action: 'stop', failed: false },
  },
  failed: {
    over: { state: { kind: 'failed', failure: { kind: 'timeout' }, message: 'The agent timed out.', retryAt: null } as PartState },
    want: { words: 'Could not load more rows: The agent timed out.', action: 'retry', failed: true },
  },
  'failed with nothing loaded': {
    over: { empty: true, state: { kind: 'failed', failure: { kind: 'unreachable', message: '' }, message: 'The agent cannot be reached.', retryAt: null } as PartState },
    want: { words: 'Could not load rows: The agent cannot be reached.', action: 'retry', failed: true },
  },
  'a full page rests: more loads on scroll': { over: {}, want: null },
  'the end of the range': {
    over: { ends: true },
    want: { words: 'Oldest end of the range (10:00:00 UTC)', action: null, failed: false },
  },
  'the newest end, nothing newer held': {
    over: { ends: true, direction: 'forward', edgeT: `${(T - 30) * 1_000_000_000}` },
    want: { words: 'Newest end of the range (12:00:00 UTC)', action: null, failed: false },
  },
  'the newest end after live added newer rows': {
    over: { ends: true, direction: 'forward', edgeT: `${(T + 124) * 1_000_000_000 + 500}` },
    want: { words: 'Newest lines loaded: up to 12:02:04 UTC', action: null, failed: false },
  },
  'rows let go': { over: { requested: false, trimmed: true }, want: { words: 'Rows here were let go; they load again as you scroll.', action: null, failed: false } },
  'longer than a day: the date is shown': {
    over: { state: { kind: 'counting', waiting: null }, window: { after: T - 3 * 86400, before: T }, estimateMs: 40_000 },
    want: { words: 'Searched back to 2026-11-30 11:20:00 UTC, 37 found; about 40 s left', action: 'stop', failed: false },
  },
};

describe('the line at an end of the list', () => {
  for (const [name, c] of Object.entries(cases)) it(name, () => expect(edgeWords({ ...base, ...c.over })).toEqual(c.want));
});
