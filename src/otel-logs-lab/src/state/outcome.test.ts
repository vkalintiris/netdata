import { describe, expect, it } from 'vitest';
import type { Transport } from '../api/client';
import { ApiError } from '../api/client';
import type { Query, StatsAnswer } from '../api/wire';
import { failuresOf, marksFor, outcomeOf, outcomeStore } from './outcome';
import { StatsCoordinator } from './stats';

const Q: Query = { after: 0, before: 100, where: [{ key: 'attributes.a', op: 'contains', value: 'x' }] };
const settle = () => new Promise<void>((r) => setTimeout(r, 0));

describe('outcomes for the query bar', () => {
  it('marks searched keys and the refused condition of the same query only', () => {
    const refused = outcomeOf(Q, {
      searched: ['attributes.a', 'text'],
      state: {
        kind: 'failed',
        failure: { kind: 'rejected', error: { code: 'invalid_regex', message: 'bad', at: '/query/where/0/value' } },
        message: 'bad',
        retryAt: null,
      },
    });
    expect(refused.refusal).toEqual({ code: 'invalid_regex', message: 'bad', at: '/query/where/0/value' });
    const m = marksFor(Q.where, undefined, [refused]);
    expect([...m.searched]).toEqual(['attributes.a', 'text']);
    expect([...m.refused.values()]).toEqual(['bad']);
    expect([...m.refusals.values()]).toEqual([{ code: 'invalid_regex', message: 'bad', at: '/query/where/0/value' }]);
    expect(marksFor([], undefined, [refused]).searched.size).toBe(0);
  });

  it('names the failing sources page-wide, and says which failures retry by themselves', () => {
    const failed = (failure: Parameters<typeof outcomeOf>[1]['state'] & { kind: 'failed' }) => outcomeOf(Q, { searched: [], state: failure });
    const down = failed({ kind: 'failed', failure: { kind: 'unreachable', message: 'no route' }, message: 'no route', retryAt: null });
    const refused = failed({ kind: 'failed', failure: { kind: 'rejected', error: { code: 'invalid', message: 'bad' } }, message: 'bad', retryAt: null });
    const fine = outcomeOf(Q, { searched: [], state: { kind: 'complete' } });
    expect(fine.failure).toBeUndefined();
    expect(failuresOf([['list', down], ['stats', refused], ['other', fine]])).toEqual([
      { source: 'list', message: 'no route', transient: true },
      { source: 'stats', message: 'bad', transient: false },
    ]);
  });

  it('the statistics coordinator publishes by itself', async () => {
    const transport = (async () => {
      const a: StatsAnswer = {
        timeline: { step: 10, origin: 0, buckets: [] },
        status: { complete: true, covered: { after: 0, before: 100 }, settled_before: 0, searched: ['attributes.a'] },
      };
      return a;
    }) as unknown as Transport;
    outcomeStore.clear();
    const c = new StatsCoordinator({ transport });
    c.register({ timeline: { step: 10, origin: 0 } });
    c.setQuery(Q);
    await settle();
    await settle();
    expect(outcomeStore.all()).toEqual([{ query: Q, searched: ['attributes.a'], refusal: null }]);

    const refusing = (async () => {
      throw new ApiError({ kind: 'rejected', error: { code: 'unknown_key', message: 'no such key', at: '/query/where/0' } });
    }) as unknown as Transport;
    const c2 = new StatsCoordinator({ transport: refusing });
    c2.register({ values: 'attributes.a' });
    c2.setQuery(Q);
    await settle();
    await settle();
    expect(marksFor(Q.where, undefined, outcomeStore.all()).refused.size).toBe(1);
    c.dispose();
    c2.dispose();
  });
});
