process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { anchorFor, zoomRange } from './actions';
import { barSizeWords, csvFileName, tableHeader, tableRows, tableSizes, toCsv } from './csv';
import { gridEdges } from './grid';
import { buildModel } from './model';

const T = Date.UTC(2026, 10, 30, 4) / 1000;

describe('the table as CSV', () => {
  it('writes times with their offset, a column per series, partial and counted marks, and quotes what needs it', () => {
    const m = buildModel({
      edges: gridEdges({ after: T + 1800, before: T + 3 * 3600 }, 3600, 0),
      timeline: {
        step: 3600,
        origin: 0,
        by: 'k',
        buckets: [
          { start: T + 3600, end: T + 7200, count: 4, by: [['a,b', 1], ['=1+1', 2], [null, 1]] },
          { start: T + 7200, end: T + 3 * 3600, count: 1, by: [['a,b', 1]] },
        ],
      },
      by: 'k',
      covered: { after: T + 3600, before: T + 3 * 3600 },
      settledBefore: T + 7200,
    });
    expect(tableHeader(m)).toEqual(['start', 'end', 'count', '=1+1', 'a,b', 'no value', 'partial', 'counted', 'may still grow']);
    expect(toCsv(m, 'utc').split('\r\n')).toEqual([
      `start,end,count,'=1+1,"a,b",no value,partial,counted,may still grow`,
      '2026-11-30 04:30:00 UTC,2026-11-30 05:00:00 UTC,,,,,yes,not yet,no',
      '2026-11-30 05:00:00 UTC,2026-11-30 06:00:00 UTC,4,2,1,1,no,yes,no',
      '2026-11-30 06:00:00 UTC,2026-11-30 07:00:00 UTC,1,0,1,0,no,yes,yes',
      '',
    ]);
    expect(toCsv(m, 'local').split('\r\n')[2]).toBe('2026-11-30 07:00:00 UTC+02:00,2026-11-30 08:00:00 UTC+02:00,4,2,1,1,no,yes,no');
  });

  it('has no series columns when the chart counts only matches', () => {
    const m = buildModel({ edges: gridEdges({ after: 0, before: 10 }, 10, 0), timeline: null, by: undefined, covered: null, settledBefore: null });
    expect(tableHeader(m)).toEqual(['start', 'end', 'count', 'partial', 'counted', 'may still grow']);
    expect(csvFileName({ after: 1, before: 2 }, 'resource.attributes.service.name')).toBe(
      'otel-logs-chart-1970-01-01T00-00-01Z-to-1970-01-01T00-00-02Z-by-resource.attributes.service.name.csv',
    );
  });
});

describe('the table per hour or per day', () => {
  const plain = (edges: ReturnType<typeof gridEdges>, n: (i: number) => number, settledBefore: number | null = null) =>
    buildModel({
      edges,
      timeline: { step: edges[1]!.end - edges[1]!.start, origin: 0, buckets: edges.map((e, i) => ({ start: e.start, end: e.end, count: n(i) })) },
      by: undefined,
      covered: { after: edges[0]!.start, before: edges[edges.length - 1]!.end },
      settledBefore,
    });

  it('sums ten-minute bars per hour and per day of the zone, marking partial first and last rows', () => {
    // 04:30 to 07:20 UTC in bars of ten minutes.
    const m = plain(gridEdges({ after: T + 1800, before: T + 3 * 3600 + 1200 }, 600, 0), () => 1, T + 3 * 3600);
    expect(barSizeWords(m)).toBe('per 10 min');
    expect(tableSizes(m, 'utc')).toEqual(['bars', 'hour', 'day']);
    const rows = tableRows(m, 'utc', 'hour');
    expect(rows.map((r) => [r.start, r.end, r.count, r.partial, r.growing])).toEqual([
      ['2026-11-30 04:30:00 UTC', '2026-11-30 05:00:00 UTC', 3, true, false],
      ['2026-11-30 05:00:00 UTC', '2026-11-30 06:00:00 UTC', 6, false, false],
      ['2026-11-30 06:00:00 UTC', '2026-11-30 07:00:00 UTC', 6, false, false],
      ['2026-11-30 07:00:00 UTC', '2026-11-30 07:20:00 UTC', 2, true, true],
    ]);
    expect(tableRows(m, 'utc', 'day').map((r) => [r.count, r.partial])).toEqual([[17, true]]);
    expect(toCsv(m, 'utc', 'hour').split('\r\n')).toHaveLength(6);
    expect(csvFileName({ after: T, before: T + 3600 }, undefined, 'hour')).toBe('otel-logs-chart-2026-11-30T04-00-00Z-to-2026-11-30T05-00-00Z-per-hour.csv');
  });

  it('offers no hour when bars cross the hours of the zone, and keeps a day of 25 hours as one row', () => {
    // Half-hour bars at :15 and :45 cross every hour.
    const m = plain(gridEdges({ after: T + 900, before: T + 4 * 3600 + 900 }, 1800, 900), () => 1);
    expect(tableSizes(m, 'utc')).toEqual(['bars', 'day']);
    // Europe/Athens leaves summer time on 2026-10-25: that local day has 25 hours.
    const day = Date.UTC(2026, 9, 24, 21) / 1000;
    const hours = plain(gridEdges({ after: day, before: day + 25 * 3600 }, 3600, 0), () => 2);
    const rows = tableRows(hours, 'local', 'day');
    expect(rows.map((r) => [r.start, r.end, r.count, r.partial])).toEqual([['2026-10-25 00:00:00 UTC+03:00', '2026-10-26 00:00:00 UTC+02:00', 50, false]]);
    expect(tableSizes(hours, 'local')).toEqual(['bars', 'day']);
  });

  it('a row of bars not all counted says partly, and blank when none is', () => {
    const edges = gridEdges({ after: T, before: T + 2 * 3600 }, 1800, 0);
    const m = buildModel({ edges, timeline: { step: 1800, origin: 0, buckets: [{ start: T, end: T + 1800, count: 5 }] }, by: undefined, covered: { after: T, before: T + 1800 }, settledBefore: null });
    expect(tableRows(m, 'utc', 'hour').map((r) => [r.count, r.counted])).toEqual([
      [5, 'partly'],
      [null, 'not yet'],
    ]);
  });
});

describe('zoom and bars', () => {
  const w = { after: 100, before: 1000 };
  it('zooms to the dragged seconds, within the window', () => {
    expect(zoomRange(300.4, 200.6, w)).toEqual({ after: 200, before: 301 });
    expect(zoomRange(50, 2000, w)).toBeNull();
    expect(zoomRange(10.2, 10.4, w)).toBeNull();
    expect(zoomRange(150, 150.2, w)).toEqual({ after: 150, before: 151 });
  });

  it('opens the list at the bar newest instant, or its oldest when the list is oldest first', () => {
    const bar = { start: 100, end: 200, partial: false };
    expect(anchorFor(bar, 'newest')).toBe('t:199999999999');
    expect(anchorFor(bar, 'oldest')).toBe('t:100000000000');
  });
});
