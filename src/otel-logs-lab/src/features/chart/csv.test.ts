process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { anchorFor, zoomRange } from './actions';
import { csvFileName, tableHeader, toCsv } from './csv';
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
    expect(csvFileName({ after: 1, before: 2 }, 'resource.attributes.service.name')).toBe('otel-logs-chart-1-2-by-resource.attributes.service.name.csv');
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
