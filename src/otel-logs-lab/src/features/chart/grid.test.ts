// A zone with daylight saving, where calendar days are hard (2026-10-25 has 25 hours in Athens).
process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { chooseGrid, edgeAt, freshGrid, gridEdges, targetBuckets } from './grid';

const H = 3600;
const D = 86_400;
// 2026-09-01 00:00:00 UTC and 2026-11-30 06:34:57 UTC: a 90-day window that crosses the October change.
const SEP1 = Date.UTC(2026, 8, 1) / 1000;
const NOV30 = Date.UTC(2026, 10, 30, 6, 34, 57) / 1000;

describe('targetBuckets', () => {
  it('gives about one bar per 4 px, within bounds', () => {
    expect([targetBuckets(0), targetBuckets(800), targetBuckets(5000)]).toEqual([12, 200, 360]);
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
  it('asks a step of an hour or less for a short range', () => {
    const w = { after: NOV30 - H, before: NOV30 };
    const g = freshGrid(w, 'local', 200);
    expect({ step: g.step, origin: g.origin, byDay: g.byDay, bars: g.edges.length }).toEqual({ step: 30, origin: 0, byDay: false, bars: 121 });
    expect(g.edges[0]!.partial && g.edges.at(-1)!.partial).toBe(true);
  });

  it('draws 90 days by local calendar day, asked hourly, a 25-hour day included', () => {
    const w = { after: SEP1, before: NOV30 };
    const g = freshGrid(w, 'local', 200);
    expect({ step: g.step, byDay: g.byDay }).toEqual({ step: H, byDay: true });
    // Local midnights: every inner day starts on the hourly grid the timeline asks.
    for (const e of g.edges.slice(1)) expect((e.start - g.origin) % g.step).toBe(0);
    const lengths = g.edges.filter((e) => !e.partial).map((e) => e.end - e.start);
    expect(new Set(lengths)).toEqual(new Set([D, D + H]));
    expect(lengths.filter((l) => l === D + H)).toHaveLength(1);
    // 2026-09-01 00:00 UTC is 03:00 in Athens: the first day is partial, as is the last.
    expect(g.edges[0]).toEqual({ start: SEP1, end: SEP1 + 21 * H, partial: true });
    expect(g.edges.at(-1)!.partial).toBe(true);
    expect(g.edges).toHaveLength(91);
  });

  it('draws 90 days by UTC day when the zone of display is UTC', () => {
    const g = freshGrid({ after: SEP1, before: NOV30 }, 'utc', 200);
    expect({ step: g.step, origin: g.origin, byDay: g.byDay }).toEqual({ step: H, origin: 0, byDay: true });
    expect(g.edges.slice(0, -1).every((e) => e.end - e.start === D && e.start % D === 0)).toBe(true);
    expect(g.edges[0]!.partial).toBe(false);
    expect(g.edges.at(-1)).toEqual({ start: Date.UTC(2026, 10, 30) / 1000, end: NOV30, partial: true });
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
    const g = freshGrid(week, 'local', 100);
    expect(g.byDay).toBe(true);
    expect(chooseGrid(week, 'local', 101, g)).toBe(g);
  });

  it('chooses afresh after a real change of width, window or zone', () => {
    const g = freshGrid(w, 'local', 240);
    expect(chooseGrid(w, 'local', 60, g).step).toBe(60);
    expect(chooseGrid({ ...w, before: w.before + 1 }, 'local', 240, g)).not.toBe(g);
    expect(chooseGrid(w, 'utc', 240, g)).not.toBe(g);
  });
});

describe('edgeAt', () => {
  it('finds the bar holding an instant, ends excluded', () => {
    const edges = gridEdges({ after: 0, before: 300 }, 100, 0);
    expect([edgeAt(edges, 0), edgeAt(edges, 99.9), edgeAt(edges, 100), edgeAt(edges, 300), edgeAt(edges, -1)]).toEqual([0, 0, 1, null, null]);
  });
});
