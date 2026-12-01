import { describe, expect, it } from 'vitest';
import { validateAnswer } from './validate';

const status = { complete: true, covered: { after: 0, before: 100 }, settled_before: 0, issues: [] as unknown[] };
const stats = (timeline: unknown, issues: unknown[] = []) => ({ timeline, status: { ...status, issues } });

describe('the stats answer as the plugin built it (R5)', () => {
  it('takes buckets clipped to the call, with by, uncounted and unlisted on every bucket or none', () => {
    const ok = stats({
      step: 10,
      origin: 0,
      by: 'k',
      buckets: [
        { start: 30, end: 32, count: 3, by: [['a', 1], [null, 1]], uncounted: 1, unlisted: 0 },
        { start: 40, end: 50, count: 2, by: [], uncounted: 0, unlisted: 2 },
      ],
    });
    expect(validateAnswer('stats', ok)).toEqual([]);
  });

  it('reports a by, uncounted or unlisted that is not on every bucket', () => {
    const answer = stats({
      step: 10,
      origin: 0,
      by: 'k',
      buckets: [
        { start: 0, end: 10, count: 1, by: [['a', 1]], unlisted: 0 },
        { start: 10, end: 20, count: 1 },
      ],
    });
    expect(validateAnswer('stats', answer)).toEqual([
      '.timeline.buckets[1].by: missing while the timeline has by',
      '.timeline.buckets: unlisted on 1 of 2 buckets',
    ]);
    const noBy = stats({ step: 10, origin: 0, buckets: [{ start: 0, end: 10, count: 1, by: [] }] });
    expect(validateAnswer('stats', noBy)).toEqual(['.timeline.buckets[0].by: present while the timeline has no by']);
  });

  it('requires the section of an uncounted issue', () => {
    const tl = { step: 10, origin: 0, buckets: [] };
    expect(validateAnswer('stats', stats(tl, [{ kind: 'uncounted', section: 'values', key: 'k', records: 1, files: 1 }]))).toEqual([]);
    expect(validateAnswer('stats', stats(tl, [{ kind: 'uncounted', key: 'k', records: 1, files: 1 }]))).toEqual(['.status.issues[0].section: missing']);
  });

  it('takes values that could and could not be counted', () => {
    const answer = {
      values: [
        { key: 'a', countable: true, matches: 5, null: 1, values: [['x', 4]], truncated: false },
        { key: 'b', countable: false, distinct_at_least: 1200 },
      ],
      status,
    };
    expect(validateAnswer('stats', answer)).toEqual([]);
  });
});
