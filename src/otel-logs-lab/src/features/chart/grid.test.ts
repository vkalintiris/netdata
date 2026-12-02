// A zone with daylight saving, where calendar days are hard (2026-10-25 has 25 hours in Athens).
process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { BY_BUCKETS_MAX } from '../../api/wire';
import { chooseGrid, clockEdges, edgeAt, edgesOf, freshGrid, gridEdges, targetBuckets, timelineStep } from './grid';

const H = 3600;
const D = 86_400;
// 2026-09-01 00:00:00 UTC and 2026-11-30 06:34:57 UTC: a 90-day window that crosses the October change.
const SEP1 = Date.UTC(2026, 8, 1) / 1000;
const NOV30 = Date.UTC(2026, 10, 30, 6, 34, 57) / 1000;
const shape = (g: ReturnType<typeof freshGrid>) => ({ step: g.step, origin: g.origin, hours: g.hours, bars: g.edges.length });

describe('targetBuckets', () => {
  it('gives about one bar per 5 px, in a band of 60 to 180', () => {
    expect([targetBuckets(0), targetBuckets(600), targetBuckets(800), targetBuckets(5000)]).toEqual([60, 120, 160, 180]);
  });
});

describe('gridEdges', () => {
  it('clips the first and last buckets to the window and marks them partial', () => {
    expect(gridEdges({ after: 100, before: 400 }, 120, 0)).toEqual([
      { start: 100, end: 120, partial: true },
      { start: 120, end: 240, partial: false },
      { start: 240, end: 360, partial: false },
      { start: 360, end: 400, partial: true },
    ]);
  });
});

describe('freshGrid', () => {
  it('asks a step of an hour or less for a short range, one bar per bucket', () => {
    const g = freshGrid({ after: NOV30 - H, before: NOV30 }, 'local', 160);
    expect(shape(g)).toEqual({ step: 30, origin: 0, hours: null, bars: 121 });
    expect(g.edges[0]!.partial && g.edges.at(-1)!.partial).toBe(true);
  });

  it('keeps a week within the band: hourly bars when they fit, else bars of 2 hours from local midnight', () => {
    const week = { after: NOV30 - 7 * D, before: NOV30 };
    expect(shape(freshGrid(week, 'local', 180))).toEqual({ step: H, origin: 0, hours: null, bars: 169 });
    const g = freshGrid(week, 'local', 120);
    expect({ step: g.step, hours: g.hours, bars: g.edges.length }).toEqual({ step: H, hours: 2, bars: 85 });
    // Local midnight is 22:00 UTC: bars start on even local hours.
    for (const e of g.edges.slice(1)) expect(((e.start + 2 * H) / H) % 2).toBe(0);
  });

  it('draws 90 days by local calendar day when 12-hour bars do not fit, a 25-hour day included', () => {
    const g = freshGrid({ after: SEP1, before: NOV30 }, 'local', 100);
    expect({ step: g.step, hours: g.hours }).toEqual({ step: H, hours: 24 });
    for (const e of g.edges.slice(1)) expect((e.start - g.origin) % g.step).toBe(0);
    const lengths = g.edges.filter((e) => !e.partial).map((e) => e.end - e.start);
    expect(new Set(lengths)).toEqual(new Set([D, D + H]));
    expect(lengths.filter((l) => l === D + H)).toHaveLength(1);
    // 2026-09-01 00:00 UTC is 03:00 in Athens: the first day is partial, as is the last.
    expect(g.edges[0]).toEqual({ start: SEP1, end: SEP1 + 21 * H, partial: true });
    expect(g.edges.at(-1)!.partial).toBe(true);
    expect(g.edges).toHaveLength(91);
    // At a wider chart the same range is drawn in half days.
    expect(freshGrid({ after: SEP1, before: NOV30 }, 'local', 200).hours).toBe(12);
  });

  it('draws 90 days by UTC day when the zone of display is UTC', () => {
    const g = freshGrid({ after: SEP1, before: NOV30 }, 'utc', 100);
    expect({ step: g.step, origin: g.origin, hours: g.hours }).toEqual({ step: H, origin: 0, hours: 24 });
    expect(g.edges.slice(0, -1).every((e) => e.end - e.start === D && e.start % D === 0)).toBe(true);
    expect(g.edges[0]!.partial).toBe(false);
    expect(g.edges.at(-1)).toEqual({ start: Date.UTC(2026, 10, 30) / 1000, end: NOV30, partial: true });
  });
});

describe('clockEdges', () => {
  it('groups by the hours of the zone clock, so the group holding the change of clock is 7 hours', () => {
    const w = { after: Date.UTC(2026, 9, 23, 21) / 1000, before: Date.UTC(2026, 9, 25, 22) / 1000 };
    const edges = clockEdges(w, 6, 'local');
    expect(edges.every((e) => !e.partial)).toBe(true);
    expect(edges.map((e) => (e.end - e.start) / H)).toEqual([6, 6, 6, 6, 7, 6, 6, 6]);
  });
});

describe('chooseGrid', () => {
  const w = { after: NOV30 - H, before: NOV30 };

  it('keeps the grid across small resizes near a threshold', () => {
    const at240 = freshGrid(w, 'local', 240);
    expect(at240.step).toBe(15);
    expect(freshGrid(w, 'local', 239).step).toBe(30);
    expect(chooseGrid(w, 'local', 239, at240)).toBe(at240);
    expect(chooseGrid(w, 'local', 241, chooseGrid(w, 'local', 239, at240))).toBe(at240);
  });

  it('returns the same grid when choosing afresh gives the same one', () => {
    const week = { after: NOV30 - 7 * D, before: NOV30 };
    const g = freshGrid(week, 'local', 60);
    expect(g.hours).toBe(3);
    expect(chooseGrid(week, 'local', 61, g)).toBe(g);
  });

  it('chooses afresh after a real change of width, window or zone', () => {
    const g = freshGrid(w, 'local', 240);
    expect(chooseGrid(w, 'local', 60, g).step).toBe(60);
    expect(chooseGrid({ ...w, before: w.before + 1 }, 'local', 240, g)).not.toBe(g);
    expect(chooseGrid(w, 'utc', 240, g)).not.toBe(g);
  });
});

describe('edgesOf', () => {
  it('gives the same grid bars over a window that slid', () => {
    const g = freshGrid({ after: NOV30 - 7 * D, before: NOV30 }, 'local', 120);
    const slid = edgesOf(g, { after: NOV30 - 7 * D + 600, before: NOV30 + 600 });
    expect(slid.slice(1, -1)).toEqual(g.edges.slice(1, -1));
    expect(slid.at(-1)!.end).toBe(NOV30 + 600);
  });
});

describe('edgeAt', () => {
  it('finds the bar holding an instant, ends excluded', () => {
    const edges = gridEdges({ after: 0, before: 300 }, 100, 0);
    expect([edgeAt(edges, 0), edgeAt(edges, 99.9), edgeAt(edges, 100), edgeAt(edges, 300), edgeAt(edges, -1)]).toEqual([0, 0, 1, null, null]);
  });
});

describe('the step a timeline with `by` asks (R10: at most 2,000 buckets)', () => {
  const day = 86_400;
  const end = Date.UTC(2026, 11, 2) / 1000;
  for (const days of [7, 30, 83, 90, 95, 365])
    it(`over ${days} days, a chart by a field never asks more than 2,000 buckets, and its bars still add up`, () => {
      const w = { after: end - days * day, before: end };
      const g = freshGrid(w, 'utc', 180);
      const t = timelineStep(g, w, true);
      expect(Math.ceil((w.before - w.after) / t.step)).toBeLessThanOrEqual(BY_BUCKETS_MAX);
      // Without a breakdown the grid's own step is asked.
      expect(timelineStep(g, w, false)).toEqual({ step: g.step, origin: g.origin });
      // Grouped bars are whole multiples of the step asked, and in UTC every bar starts on it.
      if (g.hours !== null) {
        expect((g.hours * 3600) % t.step).toBe(0);
        for (const e of g.edges.slice(1)) expect((e.start - t.origin) % t.step).toBe(0);
      }
    });
});

it('across a change of the clock, a chart by a field over 90 local days still asks at most 2,000 buckets', () => {
  const w = { after: SEP1, before: NOV30 };
  const g = freshGrid(w, 'local', 180);
  const t = timelineStep(g, w, true);
  expect(Math.ceil((w.before - w.after) / t.step)).toBeLessThanOrEqual(BY_BUCKETS_MAX);
  expect((g.hours! * 3600) % t.step).toBe(0);
});
