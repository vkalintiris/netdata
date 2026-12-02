import { describe, expect, it } from 'vitest';
import { emptyProgress } from './run';
import { leftWordsOf } from './words';

describe('the time left in words', () => {
  const p = { ...emptyProgress(), rows: 7000, bytes: 16_100_000, pages: 7 };

  it('says which ceiling the file will stop at, once it can tell', () => {
    const cases: Record<string, [Parameters<typeof leftWordsOf>[0], string]> = {
      'not known yet': [null, 'time left: not known yet'],
      'the records end first': [{ ms: 90_000, rough: false, stopsAt: null }, 'about 2 min left'],
      'the byte ceiling first': [
        { ms: 240_000, rough: false, stopsAt: { which: 'bytes', rows: 434_782 } },
        'about 4 min left. More records match than fit: the file will stop at the ceiling of 1 GB (about 434,782 rows at 2.3 kB a row so far).',
      ],
      'the row ceiling first, judged from the range': [
        { ms: 240_000, rough: true, stopsAt: { which: 'rows', rows: 1_000_000 } },
        'about 4 min left, judged from the part of the range walked so far. More records match than fit: the file will stop at the ceiling of 1,000,000 rows.',
      ],
    };
    for (const [name, [left, want]] of Object.entries(cases)) expect(leftWordsOf(left, p, 'disk'), name).toBe(want);
  });
});
