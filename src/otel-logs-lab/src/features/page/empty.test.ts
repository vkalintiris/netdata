import { describe, expect, it } from 'vitest';
import type { Condition, StatsAnswer } from '../../api/wire';
import { handle } from '../../fake/plugin';
import { matchesOfQuery, rangeIsEmpty, verdictOf, widerSpan, type Signals } from './empty';

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const BEFORE = Math.floor(NOW / 1000) + 1;
const AFTER = BEFORE - 6 * 3600;

/** The fake's whole answer in one call (it answers `stats` in parts: walk them). */
function statsOf(where: Condition[], body: Record<string, unknown>): { total: number; level: StatsAnswer['values'] } {
  let total = 0;
  const merged = new Map<string | null, number>();
  let matches = 0;
  let none = 0;
  let next: unknown;
  do {
    const req = { op: 'stats', query: { after: AFTER, before: BEFORE, where }, ...body, ...(next ? { next } : {}) };
    const a = JSON.parse(handle(req, { scenario: 'small', seed: 1, nowMs: NOW }).body) as StatsAnswer;
    total += (a.timeline?.buckets ?? []).reduce((s, b) => s + b.count, 0);
    const v = a.values?.[0];
    if (v && v.countable) {
      matches += v.matches;
      none += v.null;
      for (const [k, n] of v.values) merged.set(k, (merged.get(k) ?? 0) + n);
    }
    next = a.status.next;
  } while (next);
  return { total, level: [{ key: 'level', countable: true, matches, null: none, values: [...merged.entries()], truncated: false }] };
}

describe('the matches of the whole question from the counts of level', () => {
  const cases: Record<string, Condition[]> = {
    'no condition': [],
    'a condition on another key': [{ key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] }],
    'level in': [{ key: 'level', op: 'in', values: ['error', 'warn'] }],
    'level not in, with no severity': [{ key: 'level', op: 'not_in', values: ['info', null] }],
    'level is missing': [{ key: 'level', op: 'in', values: [null, 'unknown'] }],
    'level at least warn': [{ key: 'level', op: 'gte', value: 'warn' }],
    'level between debug and warn': [
      { key: 'level', op: 'gt', value: 'debug' },
      { key: 'level', op: 'lte', value: 'warn' },
    ],
    'level contains': [{ key: 'level', op: 'contains', value: 'RR' }],
    'level matches': [{ key: 'level', op: 'regex', value: 'w.*|fatal' }],
  };
  for (const [name, where] of Object.entries(cases))
    it(`equals the chart's total: ${name}`, () => {
      const chart = statsOf(where, { timeline: { step: 3600, origin: 0 } });
      // The counts of `level` are asked without the conditions on `level`, as the plugin counts them.
      const counts = statsOf(where, { values: [{ key: 'level' }] }).level![0]!;
      if (!counts.countable) throw new Error('level is always countable');
      // A vacuous zero would prove nothing: every case matches some records of the fake.
      expect(chart.total).toBeGreaterThan(0);
      expect(matchesOfQuery(counts, where)).toBe(chart.total);
    });
});

describe('the verdict', () => {
  const known = (n: number) => ({ state: 'known' as const, n });
  const unknown = { state: 'unknown' as const };
  const base: Signals = { matches: known(0), partial: false, filtered: true, serviceCondition: false, rangeNames: known(40), everNames: unknown };

  it('says nothing while the count is not known, or when something matched', () => {
    expect(verdictOf({ ...base, matches: unknown })).toEqual({ kind: 'none' });
    expect(verdictOf({ ...base, matches: { state: 'failed' } })).toEqual({ kind: 'none' });
    expect(verdictOf({ ...base, matches: known(3) })).toEqual({ kind: 'none' });
  });

  it('the conditions matched nothing in a range that holds logs', () => {
    expect(verdictOf(base)).toEqual({ kind: 'no-match', partial: false });
    expect(verdictOf({ ...base, partial: true })).toEqual({ kind: 'no-match', partial: true });
    // No names, but the services were chosen by a condition: the conditions explain it.
    expect(verdictOf({ ...base, rangeNames: known(0), serviceCondition: true })).toEqual({ kind: 'no-match', partial: false });
    // The field names failed: nothing more is known than "matched nothing".
    expect(verdictOf({ ...base, rangeNames: { state: 'failed' } })).toEqual({ kind: 'no-match', partial: false });
  });

  it('waits for the field names of the range before telling an empty range from no match', () => {
    expect(verdictOf({ ...base, rangeNames: unknown })).toEqual({ kind: 'none' });
    expect(rangeIsEmpty({ ...base, rangeNames: unknown })).toBeNull();
  });

  it('no logs in the range: unfiltered with no matches, or no names in its files', () => {
    expect(verdictOf({ ...base, filtered: false, rangeNames: unknown })).toEqual({ kind: 'no-logs', partial: false });
    expect(verdictOf({ ...base, rangeNames: known(0) })).toEqual({ kind: 'no-logs', partial: false });
    expect(verdictOf({ ...base, rangeNames: known(0), everNames: known(12) })).toEqual({ kind: 'no-logs', partial: false });
  });

  it('never received: no names over all time, unless files could not be read', () => {
    expect(verdictOf({ ...base, filtered: false, everNames: known(0) })).toEqual({ kind: 'never' });
    expect(verdictOf({ ...base, filtered: false, everNames: known(0), partial: true })).toEqual({ kind: 'no-logs', partial: true });
    expect(verdictOf({ ...base, filtered: false, everNames: { state: 'failed' } })).toEqual({ kind: 'no-logs', partial: false });
  });

  it('widens to the next preset', () => {
    const presets = [300, 900, 3600, 86400];
    expect(widerSpan(900, presets)).toBe(3600);
    expect(widerSpan(1000, presets)).toBe(3600);
    expect(widerSpan(86400, presets)).toBeNull();
  });
});
