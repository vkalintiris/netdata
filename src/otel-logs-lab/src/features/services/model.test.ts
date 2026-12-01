import { describe, expect, it } from 'vitest';
import type { TimelineAnswer } from '../../api/wire';
import { buildServices, columnOf, filterServices, levelColumns, servicesGrid, sortServices, uncountedColumns, type ServiceRow } from './model';

const W = { after: 0, before: 4800 };

function timeline(buckets: TimelineAnswer['buckets']): TimelineAnswer {
  return { step: 100, origin: 0, by: 'resource.attributes.service.name', buckets };
}

describe('buildServices', () => {
  it('adds each service over the buckets, with its share and its columns', () => {
    const m = buildServices(
      timeline([
        { start: 0, end: 100, count: 3, by: [['cart', 2], [null, 1]] },
        { start: 4700, end: 4800, count: 5, by: [['cart', 1], ['pay', 4]] },
      ]),
      W,
    );
    const col = (pairs: [number, number][]) => {
      const c = new Array<number>(48).fill(0);
      for (const [i, n] of pairs) c[i] = n;
      return c;
    };
    expect(m).toEqual({
      rows: [
        { name: 'cart', count: 3, share: 3 / 8, columns: col([[0, 2], [47, 1]]) },
        { name: 'pay', count: 4, share: 4 / 8, columns: col([[47, 4]]) },
        { name: null, count: 1, share: 1 / 8, columns: col([[0, 1]]) },
      ].sort((a, b) => b.count - a.count),
      total: 8,
      columns: 48,
      totals: col([[0, 3], [47, 5]]),
      unlisted: 0,
      uncounted: 0,
      overlap: false,
    });
  });

  const cases: Record<string, [TimelineAnswer['buckets'], { unlisted: number; uncounted: number; overlap: boolean }]> = {
    'services beyond the 200 listed': [[{ start: 0, end: 100, count: 10, by: [['a', 6]] }], { unlisted: 4, uncounted: 0, overlap: false }],
    'records not counted by service': [[{ start: 0, end: 100, count: 10, by: [['a', 6]], uncounted: 4 }], { unlisted: 0, uncounted: 4, overlap: false }],
    'records with several service names': [[{ start: 0, end: 100, count: 2, by: [['a', 2], ['b', 1]] }], { unlisted: 0, uncounted: 0, overlap: true }],
  };
  for (const [name, [buckets, want]] of Object.entries(cases)) {
    it(name, () => {
      const { unlisted, uncounted, overlap } = buildServices(timeline(buckets), W);
      expect({ unlisted, uncounted, overlap }).toEqual(want);
    });
  }

  it('is empty before an answer', () => {
    expect(buildServices(null, W)).toEqual({ rows: [], total: 0, columns: 1, totals: [0], unlisted: 0, uncounted: 0, overlap: false });
  });
});

describe('the grid and the columns', () => {
  it('asks steps of an hour or less on the zone’s whole steps', () => {
    expect(servicesGrid({ after: 0, before: 3600 }, 0)).toEqual({ step: 120, origin: 0 });
    expect(servicesGrid({ after: 0, before: 90 * 86400 }, 0)).toEqual({ step: 3600, origin: 0 });
    // A zone half an hour off UTC: edges on the zone's hours.
    expect(servicesGrid({ after: 0, before: 3 * 86400 }, 19800)).toEqual({ step: 3600, origin: 1800 });
  });

  it('places an instant in its column', () => {
    expect([0, 99, 100, 4799, 9999].map((t) => columnOf(t, W, 48))).toEqual([0, 0, 1, 47, 47]);
  });

  it('shades the columns older than the covered part while counting', () => {
    expect(uncountedColumns(W, null, false, 48)).toBe(48);
    expect(uncountedColumns(W, { after: 2400, before: 4800 }, false, 48)).toBe(24);
    expect(uncountedColumns(W, { after: 2400, before: 4800 }, true, 48)).toBe(0);
  });
});

describe('the order and the search', () => {
  const rows: ServiceRow[] = [
    { name: 'pay', count: 5, share: 0, columns: [] },
    { name: null, count: 9, share: 0, columns: [] },
    { name: 'Cart', count: 5, share: 0, columns: [] },
    { name: 'auth', count: 1, share: 0, columns: [] },
  ];
  const names = (rs: ServiceRow[]) => rs.map((r) => r.name);
  const cases: Record<string, [ServiceRow[], (string | null)[]]> = {
    'volume, largest first; ties by name': [sortServices(rows, 'volume', 'desc'), [null, 'Cart', 'pay', 'auth']],
    'volume, smallest first': [sortServices(rows, 'volume', 'asc'), ['auth', 'Cart', 'pay', null]],
    'name, ignoring case; no name last': [sortServices(rows, 'name', 'asc'), ['auth', 'Cart', 'pay', null]],
    'name, backwards; no name still last': [sortServices(rows, 'name', 'desc'), ['pay', 'Cart', 'auth', null]],
    'search, ignoring case': [filterServices(rows, 'CA'), ['Cart']],
    'search finds the records without a name': [filterServices(rows, 'no service'), [null]],
    'an empty search keeps all': [filterServices(rows, '  '), ['pay', null, 'Cart', 'auth']],
  };
  for (const [name, [got, want]] of Object.entries(cases)) it(name, () => expect(names(got)).toEqual(want));
});

describe('levelColumns', () => {
  it('adds per level and column; "no severity" is `none`', () => {
    const t: TimelineAnswer = {
      step: 100,
      origin: 0,
      by: 'level',
      buckets: [
        { start: 0, end: 100, count: 3, by: [['info', 2], [null, 1]] },
        { start: 100, end: 200, count: 1, by: [['error', 1]] },
      ],
    };
    const m = levelColumns(t, { after: 0, before: 200 });
    expect(m.columns).toBe(2);
    expect(Object.fromEntries(m.series)).toEqual({ info: [2, 0], none: [1, 0], error: [0, 1] });
    expect(m.totals).toEqual([3, 1]);
  });
});
