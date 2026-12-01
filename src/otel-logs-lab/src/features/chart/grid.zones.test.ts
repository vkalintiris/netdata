// Lord Howe Island moves its clock by half an hour (UTC+11 to UTC+10:30 on 2026-04-05): local midnights
// do not all fall on one hourly grid, so the timeline must be asked in half hours for days to be true days.
process.env.TZ = 'Australia/Lord_Howe';

import { describe, expect, it } from 'vitest';
import { foldIntoDays } from '../../lib/time';
import { freshGrid, gridEdges } from './grid';

describe('calendar days in a zone with a half-hour change', () => {
  it('asks half-hour buckets so that every local day starts on the grid', () => {
    const w = { after: Date.UTC(2026, 2, 20) / 1000, before: Date.UTC(2026, 3, 20) / 1000 };
    const g = freshGrid(w, 'local', 20);
    expect(g.byDay).toBe(true);
    expect(g.step).toBe(1800);
    for (const e of g.edges.slice(1)) expect((e.start - g.origin) % g.step).toBe(0);
    // One day of 24.5 hours, the day of the change.
    expect(g.edges.filter((e) => !e.partial && e.end - e.start === 88_200)).toHaveLength(1);

    // Buckets on the asked grid add into the days without one being split.
    const buckets = gridEdges(w, g.step, g.origin).map((e) => ({ start: e.start, count: 1 }));
    const sums = foldIntoDays(buckets, g.edges);
    expect(sums.reduce((a, b) => a + b, 0)).toBe(buckets.length);
    expect(sums[g.edges.findIndex((e) => e.end - e.start === 88_200)]).toBe(49);
  });
});
