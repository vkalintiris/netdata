import { describe, expect, it } from 'vitest';
import type { TimelineAnswer } from '../../api/wire';
import { axisEnds, buildServices, columnOf, filterServices, levelColumns, servicesGrid, sortServices, uncountedColumns, type ServiceRow } from './model';

const W = { after: 0, before: 4800 };
const NO_ERRORS = { errors: null, errorShare: null, errorColumns: [] };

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
        { name: 'cart', count: 3, share: 3 / 8, columns: col([[0, 2], [47, 1]]), ...NO_ERRORS },
        { name: 'pay', count: 4, share: 4 / 8, columns: col([[47, 4]]), ...NO_ERRORS },
        { name: null, count: 1, share: 1 / 8, columns: col([[0, 1]]), ...NO_ERRORS },
      ].sort((a, b) => b.count - a.count),
      total: 8,
      columns: 48,
      totals: col([[0, 3], [47, 5]]),
      unlisted: 0,
      uncounted: 0,
      overlap: false,
      errors: null,
    });
  });

  it('adds each service’s errors from the timeline under "level is at least error"', () => {
    const records = timeline([
      { start: 0, end: 100, count: 6, by: [['cart', 4], ['pay', 1], [null, 1]] },
      { start: 4700, end: 4800, count: 4, by: [['cart', 4]] },
    ]);
    const errors = timeline([
      { start: 0, end: 100, count: 2, by: [['cart', 1], [null, 1]] },
      { start: 4700, end: 4800, count: 1, by: [['cart', 1]] },
    ]);
    const m = buildServices(records, W, errors);
    const col = (pairs: [number, number][]) => {
      const c = new Array<number>(48).fill(0);
      for (const [i, n] of pairs) c[i] = n;
      return c;
    };
    expect(m.errors).toBe(3);
    expect(m.rows.map(({ name, errors, errorShare, errorColumns }) => ({ name, errors, errorShare, errorColumns }))).toEqual([
      { name: 'cart', errors: 2, errorShare: 2 / 8, errorColumns: col([[0, 1], [47, 1]]) },
      { name: 'pay', errors: 0, errorShare: 0, errorColumns: col([]) },
      { name: null, errors: 1, errorShare: 1, errorColumns: col([[0, 1]]) },
    ]);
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
    expect(buildServices(null, W)).toEqual({ rows: [], total: 0, columns: 1, totals: [0], unlisted: 0, uncounted: 0, overlap: false, errors: null });
  });
});

describe('the grid and the columns', () => {
  it('asks steps of an hour or less on the zone’s whole steps, and few enough buckets for a timeline by service', () => {
    expect(servicesGrid({ after: 0, before: 3600 }, 0)).toEqual({ step: 120, origin: 0 });
    expect(servicesGrid({ after: 0, before: 80 * 86400 }, 0)).toEqual({ step: 3600, origin: 0 });
    // Past 2,000 hours the plugin refuses a timeline with `by` (R10): two-hour buckets.
    expect(servicesGrid({ after: 0, before: 90 * 86400 }, 0)).toEqual({ step: 7200, origin: 0 });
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
  const row = (name: string | null, count: number, errors: number | null): ServiceRow => ({
    name,
    count,
    share: 0,
    columns: [],
    errors,
    errorShare: errors === null ? null : errors / count,
    errorColumns: [],
  });
  const rows: ServiceRow[] = [row('pay', 5, 1), row(null, 9, 0), row('Cart', 5, 4), row('auth', 1, 1)];
  const counting: ServiceRow[] = [row('pay', 5, null), row('Cart', 5, 2)];
  const names = (rs: ServiceRow[]) => rs.map((r) => r.name);
  const cases: Record<string, [ServiceRow[], (string | null)[]]> = {
    'volume, largest first; ties by name': [sortServices(rows, 'volume', 'desc'), [null, 'Cart', 'pay', 'auth']],
    'volume, smallest first': [sortServices(rows, 'volume', 'asc'), ['auth', 'Cart', 'pay', null]],
    'name, ignoring case; no name last': [sortServices(rows, 'name', 'asc'), ['auth', 'Cart', 'pay', null]],
    'name, backwards; no name still last': [sortServices(rows, 'name', 'desc'), ['pay', 'Cart', 'auth', null]],
    'errors, most first; ties by records': [sortServices(rows, 'errors', 'desc'), ['Cart', 'pay', 'auth', null]],
    'errors, fewest first': [sortServices(rows, 'errors', 'asc'), [null, 'auth', 'pay', 'Cart']],
    'error share, highest first': [sortServices(rows, 'errorShare', 'desc'), ['auth', 'Cart', 'pay', null]],
    'a row without errors yet sorts last either way': [sortServices(counting, 'errors', 'asc'), ['Cart', 'pay']],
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

describe('the ends of the small charts', () => {
  it('times of day, with the month and day across days; the zone at the end when not compact', () => {
    const after = Date.UTC(2026, 11, 2, 5, 12, 30) / 1000;
    expect(axisEnds({ after, before: after + 6 * 3600 }, 'utc')).toEqual({ start: '05:12:30', end: '11:12:30 UTC' });
    expect(axisEnds({ after, before: after + 6 * 3600 }, 'utc', true)).toEqual({ start: '05:12', end: '11:12' });
    expect(axisEnds({ after, before: after + 2 * 86_400 }, 'utc', true)).toEqual({ start: '12-02 05:12', end: '12-04 05:12' });
  });
});
