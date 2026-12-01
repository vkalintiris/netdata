import { describe, expect, it } from 'vitest';
import type { ConnectionState } from '../../state/connection';
import { shownTroubles } from './ConnectionBanner';

const notJson = { kind: 'not_json' as const, message: '' };
const drift = (p: string) => ({ kind: 'drift' as const, problems: [p] });

describe('the troubles the page shows', () => {
  it('an answer that was not JSON shows only while a part still fails (usability pass 1, finding 9)', () => {
    const s: ConnectionState = { reach: null, understanding: [{ op: 'fields', failure: notJson, since: 1, last: 2, calls: 1 }] };
    expect(shownTroubles(s, true, 0)).toHaveLength(1);
    expect(shownTroubles(s, false, 0)).toEqual([]);
  });

  it('Retry everything hides what came before it; a later failure shows again', () => {
    const s: ConnectionState = { reach: { failure: { kind: 'timeout' }, since: 1, last: 5, calls: 3 }, understanding: [] };
    expect(shownTroubles(s, true, 5)).toEqual([]);
    expect(shownTroubles({ ...s, reach: { ...s.reach!, last: 6 } }, true, 5)).toHaveLength(1);
  });

  it('one sentence per kind: drift of several operations adds up', () => {
    const s: ConnectionState = {
      reach: null,
      understanding: [
        { op: 'rows', failure: drift('/a'), since: 3, last: 4, calls: 1 },
        { op: 'stats', failure: drift('/b'), since: 2, last: 6, calls: 2 },
      ],
    };
    expect(shownTroubles(s, false, 0)).toEqual([{ failure: { kind: 'drift', problems: ['/a', '/b'] }, since: 2, last: 6, calls: 3, severe: false }]);
  });

  it('a broken connection is shown alone', () => {
    const s: ConnectionState = {
      reach: { failure: { kind: 'unreachable', message: '' }, since: 1, last: 1, calls: 1 },
      understanding: [{ op: 'rows', failure: drift('/a'), since: 1, last: 1, calls: 1 }],
    };
    expect(shownTroubles(s, true, 0).map((t) => t.failure.kind)).toEqual(['unreachable']);
  });
});
