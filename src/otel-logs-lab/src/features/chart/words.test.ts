process.env.TZ = 'Europe/Athens';

import { describe, expect, it } from 'vitest';
import { sectionKey } from '../../state/stats';
import { axisLabels, barNotes, growWords, issueLines, liveWords, sharedWords, spanText, unlistedWords } from './words';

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
    expect(barNotes({ partial: true, coverage: 'part', growing: true }, 2, 3)).toEqual(['partial: the range ends inside it', 'partly counted', 'may still grow: records of this time may still arrive']);
    expect(barNotes({ partial: false, coverage: 'full', growing: false }, 1, 3)).toEqual([]);
    // Why it may grow: the agent accepts records up to a day late.
    expect(barNotes({ partial: false, coverage: 'full', growing: true }, 1, 3, 86_400.4)).toEqual(['may still grow: the agent still accepts records of this time (up to 24 hours late)']);
    expect(growWords(90)).toBe('may still grow: the agent still accepts records of this time (up to 2 minutes late)');
  });
});

describe('the issues line', () => {
  const issues = [
    { kind: 'source_failed' as const, files: 2 },
    { kind: 'uncounted' as const, key: 'attributes.user.id', records: 3, files: 1, section: 'timeline' as const },
  ];
  it('names the counted range, through the shared words', () => {
    expect(issueLines(issues, 'attributes.user.id')).toEqual([
      'In the counted range: 2 files could not be read',
      'In the counted range: 3 records in at least 1 file could not be counted by user.id: the field has too many values there',
    ]);
    expect(issueLines(issues.slice(0, 1), 'level')).toEqual(['In the counted range: 2 files could not be read']);
    expect(issueLines(issues.slice(0, 1), undefined)).toHaveLength(1);
  });
});

describe('the legend and the line in words', () => {
  it('says the values beyond the 200 most frequent are counted together', () => {
    expect(unlistedWords('attributes.shard')).toBe('the values of shard not among the 200 most frequent are counted together; they are in the total');
  });

  it('says what Stop also acts on only when open fields share the request', () => {
    const chart = sectionKey({ timeline: { step: 1800, origin: 0, by: 'level' } });
    const field = (k: string) => sectionKey({ values: k });
    expect(sharedWords([chart])).toBeNull();
    expect(sharedWords([])).toBeNull();
    expect(sharedWords([chart, field('a')])).toBe('(also the count of the open field)');
    expect(sharedWords([chart, field('a'), field('b')])).toBe('(also the counts of the 2 open fields)');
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
    expect(liveWords({ at: Date.UTC(2026, 10, 30, 4, 15, 2), state: { kind: 'complete' } }, w, 'utc', true)).toBe(
      'live paused: the chart covers 2026-11-30 04:00:00 – 04:15:00 UTC; as of 04:15:02',
    );
  });
});

describe('the time axis', () => {
  const t = Date.UTC(2026, 10, 28, 21) / 1000;
  it('reads 24-hour times, with the date under the first label and at each new day', () => {
    expect(axisLabels([t, t + 3 * 3600, t + 6 * 3600], 3 * 3600, 'utc')).toEqual(['21:00\n11-28', '00:00\n11-29', '03:00']);
    expect(axisLabels([t, t + 3 * 3600], 3 * 3600, 'local')).toEqual(['23:00\n11-28', '02:00\n11-29']);
    expect(axisLabels([t, t + 30], 30, 'utc')).toEqual(['21:00:00\n11-28', '21:00:30']);
    expect(axisLabels([t, t + 86_400], 86_400, 'utc')).toEqual(['11-28', '11-29']);
  });
});
