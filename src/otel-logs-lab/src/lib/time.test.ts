// Runs in a zone with daylight saving, so that the calendar arithmetic is tested where it is hard.
process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { calendarDays, foldIntoDays, formatNanos, gridFor, offsetSeconds, precisionAmong, zoneLabel } from './time';

const S = (iso: string) => Date.parse(iso) / 1000;

describe('formatting', () => {
  const ns = 1764633599123456789n;
  it('shows milliseconds, or nanoseconds when asked', () => {
    expect(formatNanos(ns, 'utc')).toBe('2025-12-01 23:59:59.123');
    expect(formatNanos(ns, 'utc', { precision: 'ns' })).toBe('2025-12-01 23:59:59.123456789');
    expect(formatNanos(ns, 'local', { date: false })).toBe('01:59:59.123');
  });

  it('names the zone', () => {
    expect(zoneLabel('utc', 0)).toBe('UTC');
    expect(zoneLabel('local', Date.parse('2026-07-01T00:00:00Z'))).toBe('UTC+03:00');
    expect(zoneLabel('local', Date.parse('2026-01-01T00:00:00Z'))).toBe('UTC+02:00');
  });

  it('shows nanoseconds when a neighbour shares the millisecond', () => {
    expect(precisionAmong(1_000_000_123n, 1_000_000_456n, undefined)).toBe('ns');
    expect(precisionAmong(1_001_000_000n, 1_000_000_000n, 2_000_000_000n)).toBe('ms');
  });
});

describe('calendar days of the zone of display', () => {
  it('a day of 23 hours where the clocks go forward', () => {
    // 2026-03-29: clocks go from 03:00 to 04:00 in Athens.
    const days = calendarDays({ after: S('2026-03-27T22:00:00Z'), before: S('2026-03-30T21:00:00Z') }, 'local');
    expect(days.map((d) => (d.end - d.start) / 3600)).toEqual([24, 23, 24]);
    expect(days[0]!.start).toBe(S('2026-03-27T22:00:00Z'));
    expect(days.every((d) => !d.partial)).toBe(true);
  });

  it('clips the first and last day, and marks them partial', () => {
    const days = calendarDays({ after: S('2026-06-01T12:00:00Z'), before: S('2026-06-02T12:00:00Z') }, 'utc');
    expect(days).toEqual([
      { start: S('2026-06-01T12:00:00Z'), end: S('2026-06-02T00:00:00Z'), partial: true },
      { start: S('2026-06-02T00:00:00Z'), end: S('2026-06-02T12:00:00Z'), partial: true },
    ]);
  });

  it('adds hours into days', () => {
    const days = calendarDays({ after: S('2026-06-01T00:00:00Z'), before: S('2026-06-03T00:00:00Z') }, 'utc');
    const buckets = [
      { start: S('2026-06-01T05:00:00Z'), count: 2 },
      { start: S('2026-06-01T23:00:00Z'), count: 3 },
      { start: S('2026-06-02T00:00:00Z'), count: 7 },
    ];
    expect(foldIntoDays(buckets, days)).toEqual([5, 7]);
  });

  it('asks for steps of an hour or less, with an origin on the zone', () => {
    expect(gridFor({ after: 0, before: 3600 }, 120, 'utc')).toEqual({ step: 30, origin: 0, byDay: false });
    expect(gridFor({ after: 0, before: 90 * 86400 }, 120, 'utc')).toEqual({ step: 3600, origin: 0, byDay: true });
    expect(offsetSeconds('local', Date.parse('2026-07-01T00:00:00Z'))).toBe(3 * 3600);
  });
});
