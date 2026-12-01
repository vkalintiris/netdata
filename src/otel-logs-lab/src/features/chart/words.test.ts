process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { barNotes, issueLines, liveWords, spanText } from './words';

const D = 86_400;
const window = { after: 0, before: 90 * D };

describe('a bar in words', () => {
  it('gives its span in the zone of display, naming both offsets across a change', () => {
    const t = Date.UTC(2026, 10, 30, 4) / 1000;
    expect(spanText(t, t + 3600, 'utc')).toBe('2026-11-30 04:00:00 – 05:00:00 UTC');
    expect(spanText(t, t + 3600, 'local')).toBe('2026-11-30 06:00:00 – 07:00:00 UTC+02:00');
    // 2026-10-25 00:00 to 2026-10-26 00:00 in Athens: 25 hours, from summer to winter time.
    const day = Date.UTC(2026, 9, 24, 21) / 1000;
    expect(spanText(day, day + 25 * 3600, 'local')).toBe('2026-10-25 00:00:00 UTC+03:00 – 2026-10-26 00:00:00 UTC+02:00');
  });

  it('notes partial, not counted, partly counted and may still grow', () => {
    expect(barNotes({ partial: true, coverage: 'none', growing: false }, 0, 3)).toEqual(['partial: the range starts inside it', 'not counted yet']);
    expect(barNotes({ partial: true, coverage: 'part', growing: true }, 2, 3)).toEqual(['partial: the range ends inside it', 'partly counted', 'may still grow']);
    expect(barNotes({ partial: false, coverage: 'full', growing: false }, 1, 3)).toEqual([]);
  });
});

describe('the issues line', () => {
  const issues = [
    { kind: 'source_failed' as const, files: 2 },
    { kind: 'uncounted' as const, key: 'attributes.user.id', records: 3, files: 1 },
    { kind: 'uncounted' as const, key: 'attributes.other', records: 1, files: 1 },
  ];
  it('names the part of the range it covers: the counted part, or all of it when done', () => {
    expect(issueLines(issues, 'attributes.user.id', window, { after: 78 * D, before: 90 * D }, false)).toEqual([
      'incomplete, in the counted range (the newest 12 of 90 days): 2 files could not be read',
      'incomplete, in the counted range (the newest 12 of 90 days): 3 records in 1 file could not be counted by user.id: the field has too many values there',
    ]);
    expect(issueLines(issues, 'level', window, window, true)).toEqual(['incomplete, in the counted range (all 90 days): 2 files could not be read']);
    expect(issueLines(issues, undefined, window, window, true)).toHaveLength(1);
  });
});

describe('live', () => {
  const w = { after: Date.UTC(2026, 10, 30, 4) / 1000, before: Date.UTC(2026, 10, 30, 4, 15) / 1000 };
  it('names the range the chart covers and when its head was counted again', () => {
    expect(liveWords({ at: Date.UTC(2026, 10, 30, 4, 15, 2), state: { kind: 'complete' } }, w, 'utc')).toBe(
      'following live: the chart covers 2026-11-30 04:00:00 – 04:15:00 UTC; as of 04:15:02',
    );
    expect(liveWords({ at: null, state: { kind: 'busy', attempt: 1, retryAt: 0 } }, w, 'utc')).toBe(
      'following live: the chart covers 2026-11-30 04:00:00 – 04:15:00 UTC; the plugin is busy, the newest part waits',
    );
  });
});
