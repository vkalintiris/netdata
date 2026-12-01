process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import type { PartState } from '../../api/parts';
import { barNotes, coverageWords, estimateWords, issueWords, newestWords, spanText, spanWords, totalWords } from './words';

const D = 86_400;
const window = { after: 0, before: 90 * D };
const newest = (days: number) => ({ after: window.before - days * D, before: window.before });

describe('spans', () => {
  it('names the range in its largest whole unit', () => {
    expect([spanWords(90 * D), spanWords(6 * 3600), spanWords(5400), spanWords(1), spanWords(36 * 3600)]).toEqual([
      '90 days',
      '6 hours',
      '90 minutes',
      '1 second',
      '36 hours',
    ]);
  });

  it('rounds the counted part down, and uses a smaller unit below one', () => {
    expect(newestWords(12.9 * D, 90 * D)).toBe('the newest 12 of 90 days');
    expect(newestWords(5 * 3600 + 59, 90 * D)).toBe('the newest 5 hours of 90 days');
    expect(newestWords(1, 3600)).toBe('the newest 1 second of 60 minutes');
  });

  it('says how long the rest may take', () => {
    expect([estimateWords(400), estimateWords(40_000), estimateWords(200_000), estimateWords(20_000_000)]).toEqual([
      'less than a second left',
      'about 40 s left',
      'about 3 min left',
      'about 6 h left',
    ]);
  });
});

describe('the total', () => {
  const counting: PartState = { kind: 'counting', waiting: null };
  it('reads N when complete, and N in the newest part while counting', () => {
    expect(totalWords(94089, { kind: 'complete' }, window, window)).toBe('94,089');
    expect(totalWords(94089, { kind: 'incomplete', issues: [] }, window, window)).toBe('94,089');
    expect(totalWords(1286, counting, newest(12), window)).toBe('1,286 in the newest 12 of 90 days');
    expect(totalWords(1286, { kind: 'failed', failure: { kind: 'aborted' } as never, message: 'x', retryAt: null }, newest(12), window)).toBe(
      '1,286 in the newest 12 of 90 days',
    );
    expect(totalWords(null, { kind: 'loading' }, null, window)).toBe('counting…');
  });
});

describe('the line under the chart', () => {
  const base = { covered: newest(12), window, estimateMs: 40_000, hasData: true };
  const line = (state: PartState) => coverageWords({ ...base, state });
  it('gives coverage with the estimate in every state, and never mixes it with issues', () => {
    expect(line({ kind: 'counting', waiting: null })).toBe('counted the newest 12 of 90 days; about 40 s left');
    expect(line({ kind: 'counting', waiting: 'stopped' })).toBe('stopped: counted the newest 12 of 90 days; about 40 s left');
    expect(line({ kind: 'counting', waiting: 'budget' })).toBe('counted the newest 12 of 90 days; waiting after 20 s of server time; about 40 s left');
    expect(line({ kind: 'busy', attempt: 2, retryAt: 0 })).toBe('waiting: the plugin is busy (attempt 2); counted the newest 12 of 90 days');
    expect(line({ kind: 'complete' })).toBe('counted all 90 days');
    expect(line({ kind: 'incomplete', issues: [] })).toBe('counted all 90 days');
    expect(line({ kind: 'loading' })).toBe('counting the newest part of the range…');
  });
});

describe('issues', () => {
  it('names each kind in words; uncounted only for the chart field', () => {
    expect(
      issueWords(
        [
          { kind: 'source_failed', files: 2, detail: 'checksum' },
          { kind: 'remote_unavailable', files: 1 },
          { kind: 'uncounted', key: 'attributes.user.id', records: 48211, files: 3 },
          { kind: 'uncounted', key: 'attributes.other', records: 1, files: 1 },
          { kind: 'budget' },
        ],
        'attributes.user.id',
      ),
    ).toEqual([
      '2 files could not be read (checksum)',
      '1 file only in remote storage could not be fetched',
      '48,211 records in 3 files could not be counted by user.id (the series "not counted")',
      'the count ended early',
    ]);
  });
});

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
