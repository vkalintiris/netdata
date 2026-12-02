import { describe, expect, it } from 'vitest';
import { validateAnswer } from './validate';

const status = { complete: true, covered: { after: 0, before: 100 }, remaining: { files: 0, bytes: 0 }, took_ms: 3, settled_before: 0, searched: [], issues: [] as unknown[] };
const stats = (timeline: unknown, issues: unknown[] = []) => ({ timeline, status: { ...status, issues } });

describe('the stats answer as the plugin built it (R5, R10)', () => {
  it('takes buckets clipped to the call, with by (positions into series), uncounted and unlisted on every bucket or none', () => {
    const ok = stats({
      step: 10,
      origin: 0,
      by: 'k',
      series: ['a', 'long', null],
      cut: [1],
      buckets: [
        { start: 30, end: 32, count: 3, by: [[0, 1], [2, 1]], uncounted: 1, unlisted: 0 },
        { start: 40, end: 50, count: 2, by: [[1, 2]], uncounted: 0, unlisted: 0 },
      ],
    });
    expect(validateAnswer('stats', ok)).toEqual([]);
  });

  it('reports a by, uncounted or unlisted that is not on every bucket', () => {
    const answer = stats({
      step: 10,
      origin: 0,
      by: 'k',
      series: ['a'],
      buckets: [
        { start: 0, end: 10, count: 1, by: [[0, 1]], unlisted: 0 },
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

  it('holds series to R10: present with by alone, each text once, null last, positions in order and in range, cut marks within', () => {
    expect(validateAnswer('stats', stats({ step: 10, origin: 0, by: 'k', buckets: [] }))).toEqual(['.timeline.series: missing while the timeline has by']);
    expect(validateAnswer('stats', stats({ step: 10, origin: 0, series: [], buckets: [] }))).toEqual(['.timeline.series: present while the timeline has no by']);
    expect(validateAnswer('stats', stats({ step: 10, origin: 0, by: 'k', series: [], buckets: [] }))).toEqual([]);
    const bad = stats({
      step: 10,
      origin: 0,
      by: 'k',
      series: ['a', null, 'a'],
      cut: [1, 5],
      buckets: [{ start: 0, end: 10, count: 2, by: [[2, 1], [0, 1], [7, 1]] }],
    });
    expect(validateAnswer('stats', bad)).toEqual([
      '.timeline.series[1]: null before the end',
      '.timeline.series[2]: listed twice',
      '.timeline.cut[1]: no such entry',
      '.timeline.cut: names null',
      '.timeline.buckets[0].by[1]: not in the order of series',
      '.timeline.buckets[0].by[2]: no such series',
    ]);
    const values = { values: [{ key: 'a', countable: true, matches: 5, null: 1, values: [['x', 4]], truncated: false, cut: [] }], status };
    expect(validateAnswer('stats', values)).toEqual(['.values[0].cut: present while empty']);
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

describe('the suggest and record answers as the plugin built them (R6)', () => {
  const st = { complete: true, covered: { after: 0, before: 10 }, remaining: { files: 0, bytes: 0 }, took_ms: 0, settled_before: 0, searched: [], issues: [] };
  it('suggest: `truncated` always, `cut` only when not empty and within `values`, a full list complete', () => {
    expect(validateAnswer('suggest', { values: ['a', 'b'], truncated: false, cut: [1], status: st })).toEqual([]);
    expect(validateAnswer('suggest', { values: ['a'], status: st })).toEqual(['.truncated: missing']);
    expect(validateAnswer('suggest', { values: ['a'], truncated: false, cut: [], status: st })).toEqual(['.cut: present while empty']);
    expect(validateAnswer('suggest', { values: ['a'], truncated: false, cut: [1], status: st })).toEqual(['.cut[0]: no such value']);
    const part = { ...st, complete: false, next: { v: 1 } };
    expect(validateAnswer('suggest', { values: ['a'], truncated: true, status: part })).toEqual(['.truncated: true while status.complete is not true']);
  });

  it('record: found, gone, or the issues of a file that cannot be read or a record too large (R11)', () => {
    expect(validateAnswer('record', { gone: true })).toEqual([]);
    expect(validateAnswer('record', { issues: [{ kind: 'too_large', bytes: 9_002_776, detail: 'the record takes 9002776 bytes' }] })).toEqual([]);
    expect(validateAnswer('record', { issues: [{ kind: 'too_large', detail: 'x' }] })).toEqual(['.issues[0].bytes: missing']);
    expect(validateAnswer('record', { issues: [{ kind: 'remote_unavailable', files: 1, detail: 'the download failed' }] })).toEqual([]);
  });
});

describe('what every answer of the plugin carries (R3, as built)', () => {
  it('requires every member of `status` but `next`', () => {
    const answer = { fields: [], services: 0, matched: 0, truncated: false, status: { complete: true, settled_before: 0 } };
    expect(validateAnswer('fields', answer)).toEqual([
      '.status.covered: missing',
      '.status.remaining: missing',
      '.status.took_ms: missing',
      '.status.searched: missing',
      '.status.issues: missing',
    ]);
  });

  it("requires an issue's detail, as the plugin always sends one", () => {
    const tl = { step: 10, origin: 0, buckets: [] };
    for (const kind of ['source_failed', 'remote_unavailable']) {
      expect(validateAnswer('stats', stats(tl, [{ kind, files: 1, detail: 'why' }]))).toEqual([]);
      expect(validateAnswer('stats', stats(tl, [{ kind, files: 1 }]))).toEqual(['.status.issues[0].detail: missing']);
    }
    expect(validateAnswer('stats', stats(tl, [{ kind: 'budget' }]))).toEqual(['.status.issues[0].detail: missing']);
    // Unreadable catalogs: one issue that counts no file.
    expect(validateAnswer('stats', stats(tl, [{ kind: 'remote_unavailable', files: 0, detail: 'the catalog could not be read' }]))).toEqual([]);
  });

  it('takes no "no value" among counted values: it is in `null`', () => {
    const answer = { values: [{ key: 'a', countable: true, matches: 5, null: 1, values: [[null, 1]], truncated: false }], status };
    expect(validateAnswer('stats', answer)).toEqual(['.values[0].values[0][0]: expected string, got null']);
  });
});
