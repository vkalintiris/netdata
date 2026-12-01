// A zone with daylight saving, so that the local cases do not depend on the machine.
process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { formatNanos } from '../../lib/time';
import { anchorOf, humanSpan, parseAbsolute, parseInstant, parseTypedSpan, placeOf, rangeLabel, widenedRange, windowWords } from './parse';

const T = Date.UTC(2026, 10, 30, 6, 34, 56) / 1000;
const ns = (s: number, frac = 0n) => BigInt(s) * 1_000_000_000n + frac;

describe('parseInstant', () => {
  it.each([
    ['2026-11-30 06:34:56', ns(T)],
    ['2026-11-30T06:34:56', ns(T)],
    ['2026-11-30 06:34', ns(T - 56)],
    ['2026-11-30', ns(T - (6 * 3600 + 34 * 60 + 56))],
    ['2026-11-30 06:34:56.5', ns(T, 500_000_000n)],
    ['2026-11-30 06:34:56.123456789', ns(T, 123_456_789n)],
    ['2026-11-30 08:34:56+02:00', ns(T)],
    ['2026-11-30 06:34:56Z', ns(T)],
  ])('reads %s in UTC', (text, want) => {
    expect(parseInstant(text, 'utc')).toEqual({ ok: true, value: want });
  });

  it.each(['yesterday', '2026-13-01 00:00:00', '2026-02-30 00:00:00', '2026-11-30 24:00:00', '2026-11-30 06:61:00'])(
    'refuses %s',
    (text) => {
      expect(parseInstant(text, 'utc').ok).toBe(false);
    },
  );

  it('reads a time in the local zone as that zone shows it', () => {
    const p = parseInstant('2026-07-15 13:20:05', 'local');
    expect(p.ok && formatNanos(p.value, 'local', { precision: 's' })).toBe('2026-07-15 13:20:05');
  });
});

describe('parseAbsolute', () => {
  it('makes a window of whole seconds', () => {
    expect(parseAbsolute('2026-11-30 06:00:00', '2026-11-30 06:34:56', 'utc')).toEqual({ ok: true, value: { after: T - 2096, before: T } });
  });
  it.each([
    ['2026-11-30 06:00:00', '2026-11-30 05:00:00', 'The end must be after the start.'],
    ['2026-11-30 06:00:00.5', '2026-11-30 07:00:00', 'A range is in whole seconds.'],
    ['x', '2026-11-30 07:00:00', 'From: Write a time as YYYY-MM-DD HH:MM:SS.'],
  ])('refuses %s to %s', (from, to, error) => {
    expect(parseAbsolute(from, to, 'utc')).toEqual({ ok: false, error });
  });
});

describe('parseTypedSpan', () => {
  it.each([
    ['90m', 5400],
    ['3h', 10_800],
    ['last 45 minutes', 2700],
    ['Last 1 hour', 3600],
    ['2 days', 172_800],
    ['1 week', 604_800],
    ['30 sec', 30],
    ['3x', null],
    ['0m', null],
    ['minutes', null],
    ['1.5h', null],
    ['yesterday', null],
  ])('%s', (text, want) => expect(parseTypedSpan(text)).toBe(want));
});

describe('words', () => {
  it.each([
    [300, '5 minutes'],
    [3600, '1 hour'],
    [86400, '24 hours'],
    [7 * 86400, '7 days'],
    [90 * 60, '90 minutes'],
    [45, '45 seconds'],
  ])('humanSpan(%i)', (s, want) => expect(humanSpan(s)).toBe(want));

  it('labels ranges', () => {
    expect(rangeLabel({ kind: 'relative', seconds: 7200 }, 'utc')).toBe('Last 2 hours');
    expect(rangeLabel({ kind: 'absolute', after: T - 3600, before: T }, 'utc')).toBe('2026-11-30 05:34:56 to 06:34:56 UTC');
    expect(rangeLabel({ kind: 'absolute', after: T - 86400, before: T }, 'utc')).toBe('2026-11-29 06:34:56 to 2026-11-30 06:34:56 UTC');
    expect(rangeLabel({ kind: 'absolute', after: T - 3600, before: T }, 'local')).toBe('2026-11-30 07:34:56 to 08:34:56 UTC+02:00');
  });

  it('gives each end its own offset across a daylight-saving change', () => {
    const after = Date.UTC(2026, 2, 28, 10) / 1000;
    const before = Date.UTC(2026, 2, 30, 10) / 1000;
    expect(windowWords(after, before, 'local')).toBe('2026-03-28 12:00:00 UTC+02:00 to 2026-03-30 13:00:00 UTC+03:00');
    expect(windowWords(after, before, 'utc')).toBe('2026-03-28 10:00:00 to 2026-03-30 10:00:00 UTC');
  });
});

describe('go to time', () => {
  const w = { after: T - 3600, before: T };
  it('places instants against the half-open window', () => {
    expect(placeOf(w, ns(T - 3600))).toBe('inside');
    expect(placeOf(w, ns(T) - 1n)).toBe('inside');
    expect(placeOf(w, ns(T))).toBe('after');
    expect(placeOf(w, ns(T - 3600) - 1n)).toBe('before');
  });

  it.each([
    ['absolute, before', { kind: 'absolute', ...w } as const, T - 7200, { kind: 'absolute', after: T - 7260, before: T }],
    ['absolute, after', { kind: 'absolute', ...w } as const, T + 100, { kind: 'absolute', after: T - 3600, before: T + 160 }],
    ['relative, before', { kind: 'relative', seconds: 3600 } as const, T - 7200, { kind: 'relative', seconds: 7320 }],
    ['relative, after the window but not the future', { kind: 'relative', seconds: 3600 } as const, T + 5, { kind: 'relative', seconds: 3600 }],
    ['relative, in the future', { kind: 'relative', seconds: 3600 } as const, T + 100, null],
  ])('widens %s', (_name, range, t, want) => {
    expect(widenedRange(range, w, ns(t), (T + 10) * 1000)).toEqual(want);
  });

  it('anchors by nanoseconds', () => expect(anchorOf(ns(T, 5n))).toBe(`t:${T}000000005`));
});
