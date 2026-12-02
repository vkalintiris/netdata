import { describe, expect, it } from 'vitest';
import { comparisonWords, emptyOffers, rangeIsEmpty, verdictOf, widerSpan, type Signals } from './empty';
import { incompleteWords } from './EmptyState';

describe('the verdict', () => {
  const known = (n: number) => ({ state: 'known' as const, n });
  const unknown = { state: 'unknown' as const };
  const base: Signals = { matches: known(0), partial: false, filtered: true, serviceCondition: false, rangeNames: known(40), ever: 'unknown' };

  it('says nothing while the count is not known, or when something matched', () => {
    expect(verdictOf({ ...base, matches: unknown })).toEqual({ kind: 'none' });
    expect(verdictOf({ ...base, matches: { state: 'failed' } })).toEqual({ kind: 'none' });
    expect(verdictOf({ ...base, matches: known(3) })).toEqual({ kind: 'none' });
  });

  it('the conditions matched nothing in a range that holds logs', () => {
    expect(verdictOf(base)).toEqual({ kind: 'no-match', partial: false });
    expect(verdictOf({ ...base, partial: true })).toEqual({ kind: 'no-match', partial: true });
    // No names, but the services were chosen by a condition: the conditions explain it.
    // No names under the service conditions: those services have no logs here; the others are not known.
    expect(verdictOf({ ...base, rangeNames: known(0), serviceCondition: true })).toEqual({ kind: 'no-service-logs', partial: false });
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
    expect(verdictOf({ ...base, rangeNames: known(0), ever: 'received' })).toEqual({ kind: 'no-logs', partial: false });
  });

  it('never received, unless the count had issues or the check failed', () => {
    expect(verdictOf({ ...base, filtered: false, ever: 'never' })).toEqual({ kind: 'never' });
    expect(verdictOf({ ...base, filtered: false, ever: 'never', partial: true })).toEqual({ kind: 'no-logs', partial: true });
    expect(verdictOf({ ...base, filtered: false, ever: 'failed' })).toEqual({ kind: 'no-logs', partial: false });
  });

  it('widens to the next preset', () => {
    const presets = [300, 900, 3600, 86400];
    expect(widerSpan(900, presets)).toBe(3600);
    expect(widerSpan(1000, presets)).toBe(3600);
    expect(widerSpan(86400, presets)).toBeNull();
  });
});

describe('what an empty range offers', () => {
  const w = { after: 10_000, before: 13_600 };

  it('goes to the hour ending at the first whole minute after the newest record', () => {
    expect(emptyOffers(w, 7200, 5_000.5).newest).toEqual({ after: 5_040 - 3600, before: 5_040 });
    expect(emptyOffers(w, 7200, 5_040).newest).toEqual({ after: 5_100 - 3600, before: 5_100 });
    expect(emptyOffers(w, 7200, null)).toEqual({ newest: null, widen: 7200 });
  });

  it('offers widening only when the wider range reaches the newest record, or older records may lie before', () => {
    // The newest record lies before the range: the wider range must start at or before it.
    expect(emptyOffers(w, 7200, 9_000).widen).toBe(7200);
    expect(emptyOffers(w, 7200, 5_000).widen).toBeNull();
    // The newest record lies after the range: records before it are not known either way.
    expect(emptyOffers(w, 7200, 20_000).widen).toBe(7200);
    expect(emptyOffers(w, null, 9_000).widen).toBeNull();
  });
});

describe('why "nothing" covers only part of the range', () => {
  it('says the count’s own issues in the scoped words, and only those', () => {
    expect(incompleteWords([{ kind: 'source_failed', files: 2 }, { kind: 'remote_unavailable', files: 1 }])).toBe(
      ' In the counted range: 2 files could not be read; 1 file only in remote storage could not be fetched. This speaks only of the files that could be read.',
    );
    expect(incompleteWords([])).toBe(' The count is incomplete: this speaks only of what could be read.');
  });
});

describe('a comparison that matched nothing', () => {
  it('says that only numbers match, except for levels', () => {
    expect(comparisonWords({ where: [{ key: 'attributes.kind', op: 'gt', value: '5' }] })).toBe(' A comparison matches only records whose value is a number.');
    expect(comparisonWords({ where: [{ key: 'level', op: 'gte', value: 'warn' }] })).toBeNull();
    expect(comparisonWords({ where: [{ key: 'attributes.kind', op: 'in', values: ['a'] }] })).toBeNull();
  });
});
