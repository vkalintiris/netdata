process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import type { Bucket, Count } from '../../api/wire';
import { freshGrid, gridEdges } from './grid';
import { buildModel, shown, TOP_VALUES } from './model';

const edges = gridEdges({ after: 0, before: 300 }, 100, 0);
const b = (start: number, count: number, by?: Count[], uncounted?: number): Bucket => ({
  start,
  end: start + 100,
  count,
  ...(by ? { by } : {}),
  ...(uncounted ? { uncounted } : {}),
});
const all = { after: 0, before: 300 };

describe('buildModel', () => {
  it('stacks by level in the levels order, named with their letters, and totals the bars', () => {
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'level', buckets: [b(0, 5, [['error', 2], ['info', 3]]), b(200, 4, [[null, 1], ['info', 3]])] },
      by: 'level',
      covered: all,
      settledBefore: null,
    });
    expect(m.series.map((s) => [s.name, s.mark, s.total])).toEqual([
      ['info', 'I', 6],
      ['error', 'E', 2],
      ['no severity', '–', 1],
    ]);
    expect(m.bars.map((x) => [x.count, x.values])).toEqual([
      [5, [3, 2, 0]],
      [0, [0, 0, 0]],
      [4, [3, 0, 1]],
    ]);
    expect({ total: m.total, partition: m.partition, overlap: m.overlap, short: m.short }).toEqual({ total: 9, partition: true, overlap: false, short: false });
  });

  it('keeps the top values by total, folds the rest into "other" by adding, and keeps "no value" and "not counted"', () => {
    const by: Count[] = [];
    for (let i = 0; i < TOP_VALUES + 3; i++) by.push([`v${i}`, 100 - i]);
    by.push([null, 7]);
    const count = by.reduce((t, [, n]) => t + n, 0) + 5;
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'k', buckets: [b(100, count, by, 5)] },
      by: 'k',
      covered: all,
      settledBefore: null,
    });
    expect(m.series.map((s) => [s.kind, s.name, s.mark, s.total])).toEqual([
      ...Array.from({ length: TOP_VALUES }, (_, i) => ['value', `v${i}`, String(i + 1), 100 - i]),
      ['other', 'other', '+', 92 + 91 + 90],
      ['none', 'no value', '–', 7],
      ['uncounted', 'not counted', '×', 5],
    ]);
    expect(m.partition).toBe(true);
    expect(m.bars[1]!.values.reduce((t, n) => t + n, 0)).toBe(m.bars[1]!.count);
  });

  it('marks a series whose name is cut at 256 bytes (R10), and names it with "…"', () => {
    const long = 'z'.repeat(256);
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'attributes.u', cut: [long], buckets: [b(0, 5, [[long, 3], ['short', 2]])] },
      by: 'attributes.u',
      covered: all,
      settledBefore: null,
    });
    expect(m.series.map((s) => [s.value, s.name, s.cut ?? false])).toEqual([
      [long, `${long}…`, true],
      ['short', 'short', false],
    ]);
  });

  it('says the series are not a partition when a record is counted under several values', () => {
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'k', buckets: [b(0, 3, [['a', 3], ['b', 2]])] },
      by: 'k',
      covered: all,
      settledBefore: null,
    });
    expect({ partition: m.partition, overlap: m.overlap, short: m.short, total: m.total }).toEqual({ partition: false, overlap: true, short: false, total: 3 });
  });

  it('draws the records whose value is not listed as a series of their own, so the bars stay a partition', () => {
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'k', buckets: [{ ...b(0, 10, [['a', 6]]), unlisted: 4 }] },
      by: 'k',
      covered: all,
      settledBefore: null,
    });
    expect(m.series.map((s) => [s.id, s.name, s.mark, s.total])).toEqual([
      ['value=a', 'a', '1', 6],
      ['unlisted', 'values not listed', '…', 4],
    ]);
    expect({ partition: m.partition, overlap: m.overlap, short: m.short }).toEqual({ partition: true, overlap: false, short: false });
    expect(m.bars[0]!.values).toEqual([6, 4]);
  });

  it('says so when a bar lists fewer records than it counts, and computes no rest', () => {
    const m = buildModel({
      edges,
      timeline: { step: 100, origin: 0, by: 'k', buckets: [b(0, 10, [['a', 6]])] },
      by: 'k',
      covered: all,
      settledBefore: null,
    });
    expect({ partition: m.partition, overlap: m.overlap, short: m.short }).toEqual({ partition: false, overlap: false, short: true });
    expect(m.series.map((s) => [s.id, s.total])).toEqual([['value=a', 6]]);
  });

  it('shows as many values as chosen before folding the rest into "other"', () => {
    const by: Count[] = Array.from({ length: 20 }, (_, i) => [`v${i}`, 100 - i] as Count);
    const count = by.reduce((t, [, n]) => t + n, 0);
    const m = buildModel({ edges, timeline: { step: 100, origin: 0, by: 'k', buckets: [b(0, count, by)] }, by: 'k', covered: all, settledBefore: null, top: 16 });
    expect(m.series.filter((s) => s.kind === 'value')).toHaveLength(16);
    expect(m.series.at(-1)).toMatchObject({ id: 'other', total: 84 + 83 + 82 + 81 });
    expect(m.series[8]!.color).toBe(m.series[0]!.color);
    expect(m.series[8]!.mark).toBe('9');
  });

  it('marks bars not counted yet, partly counted, and newer than settled_before', () => {
    const m = buildModel({
      edges: gridEdges({ after: 50, before: 300 }, 100, 0),
      timeline: { step: 100, origin: 0, buckets: [b(150, 1)] },
      by: undefined,
      covered: { after: 150, before: 300 },
      settledBefore: 250,
    });
    expect(m.bars.map((x) => [x.start, x.end, x.partial, x.coverage, x.growing, x.values])).toEqual([
      [50, 100, true, 'none', false, [0]],
      [100, 200, false, 'part', false, [1]],
      [200, 300, false, 'full', true, [0]],
    ]);
    expect(m.series).toEqual([{ id: 'all', kind: 'all', name: 'matches', mark: '', color: '#64748b', total: 1 }]);
  });

  it('adds hourly buckets into the days of the zone', () => {
    const w = { after: Date.UTC(2026, 9, 24, 12) / 1000, before: Date.UTC(2026, 9, 26, 12) / 1000 };
    const g = freshGrid(w, 'local', 2);
    const buckets = gridEdges(w, g.step, g.origin).map((e) => b(e.start, 1, [['info', 1]]));
    const m = buildModel({ edges: g.edges, timeline: { step: g.step, origin: g.origin, by: 'level', buckets }, by: 'level', covered: w, settledBefore: null });
    // 24 Oct from 15:00 local, the whole 25-hour 25 Oct, 26 Oct up to 14:00 local.
    expect(m.bars.map((x) => [x.count, x.partial])).toEqual([
      [9, true],
      [25, false],
      [14, true],
    ]);
  });
});

describe('shown', () => {
  const query = { after: 1000, before: 2000 };
  it('is the question window until the live head was counted again', () => {
    expect(shown(query, { window: query, covered: { after: 1500, before: 2000 }, head: null })).toEqual({ window: query, covered: { after: 1500, before: 2000 } });
    expect(shown(query, { window: query, covered: query, head: { at: null } }).window).toBe(query);
  });

  it('while live, is the slid window, counted up to its new end', () => {
    const slid = { after: 1100, before: 2100 };
    expect(shown(query, { window: slid, covered: query, head: { at: 5 } })).toEqual({ window: slid, covered: { after: 1000, before: 2100 } });
  });
});
