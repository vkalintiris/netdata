import { describe, expect, it } from 'vitest';
import type { PartState } from '../api/parts';
import { coverageWords, issueWords, leftWords, newestWords, progressWords, spanWords, stateWord, totalWords } from './coverage';

const NOW = 1_796_000_000;
const window = { after: NOW - 90 * 86_400, before: NOW };
const newest = (s: number) => ({ after: NOW - s, before: NOW });
const DAY = 86_400;

describe('coverage in words', () => {
  it('says how much of the window is covered, rounded down, in the window\'s unit or a smaller one', () => {
    expect(newestWords(window, newest(12 * DAY))).toBe('the newest 12 of 90 days');
    expect(newestWords(window, newest(12.9 * DAY))).toBe('the newest 12 of 90 days');
    expect(newestWords(window, newest(5 * 3600))).toBe('the newest 5 hours of 90 days');
    expect(newestWords({ after: NOW - 6 * 3600, before: NOW }, newest(3600))).toBe('the newest 1 of 6 hours');
    expect(newestWords(window, null)).toBe('the newest 0 of 90 days');
    // Coverage outside the window does not count.
    expect(newestWords({ after: NOW - 2 * DAY, before: NOW - DAY }, newest(1.5 * DAY))).toBe('the newest 12 of 24 hours');
    expect(coverageWords(window, newest(DAY), 'listed the fields of')).toBe('listed the fields of the newest 1 of 90 days');
    expect(spanWords(36 * 3600)).toBe('36 hours');
    expect(spanWords(60 * 3600)).toBe('2.5 days');
  });

  it('gives the time left', () => {
    expect(leftWords(500)).toBe('less than a second left');
    expect(leftWords(40_000)).toBe('about 40 s left');
    expect(leftWords(180_000)).toBe('about 3 min left');
    expect(leftWords(3 * 3600_000)).toBe('about 3 h left');
  });

  it('reads N when done, and N in the newest part while counting', () => {
    expect(totalWords(94089, { kind: 'complete' }, window, window)).toBe('94,089');
    expect(totalWords(1286, { kind: 'counting', waiting: null }, window, newest(12 * DAY))).toBe('1,286 in the newest 12 of 90 days');
    expect(totalWords(null, { kind: 'loading' }, window, null)).toBe('counting…');
    expect(totalWords(null, { kind: 'failed', failure: { kind: 'timeout' }, message: 'x', retryAt: null }, window, null)).toBe('no count');
  });

  it('gives the progress line in every state; counting is never incomplete', () => {
    const line = (state: PartState, verb?: string) => progressWords({ state, window, covered: newest(12 * DAY), estimateMs: 40_000, hasData: true, verb });
    expect(line({ kind: 'counting', waiting: null })).toBe('counted the newest 12 of 90 days; about 40 s left');
    expect(line({ kind: 'counting', waiting: 'stopped' })).toBe('stopped: counted the newest 12 of 90 days; about 40 s left');
    expect(line({ kind: 'counting', waiting: 'budget' })).toBe('counted the newest 12 of 90 days; paused after 20 s of work on the agent; Continue counts the rest, about 40 s left');
    expect(line({ kind: 'busy', attempt: 2, retryAt: 0 })).toBe('waiting: the plugin is busy (attempt 2); counted the newest 12 of 90 days');
    expect(line({ kind: 'complete' })).toBe('counted all 90 days');
    expect(line({ kind: 'incomplete', issues: [] })).toBe('counted all 90 days');
    expect(line({ kind: 'loading' })).toBe('counting the newest part of the range…');
    expect(line({ kind: 'counting', waiting: null }, 'searched')).toBe('searched the newest 12 of 90 days; about 40 s left');
    expect(line({ kind: 'counting', waiting: 'budget' }, 'searched')).toBe(
      'searched the newest 12 of 90 days; paused after 20 s of work on the agent; Continue searches further, about 40 s left',
    );
    expect(stateWord({ kind: 'counting', waiting: 'budget' })).toBe('paused');
    expect(stateWord({ kind: 'counting', waiting: null })).toBe('counting');
    expect(stateWord({ kind: 'incomplete', issues: [] })).toBe('incomplete');
  });

  it('names each issue; an uncounted issue only for its own key', () => {
    expect(issueWords({ kind: 'source_failed', files: 2, detail: 'checksum' })).toBe('2 files could not be read (checksum)');
    expect(issueWords({ kind: 'remote_unavailable', files: 1 })).toBe('1 file only in remote storage could not be fetched');
    expect(issueWords({ kind: 'remote_unavailable', files: 0, detail: 'the catalog could not be read' })).toBe('the files in remote storage could not be listed: the catalog could not be read');
    // The plugin's own details as built (L3a): never the page's words twice.
    expect(issueWords({ kind: 'remote_unavailable', files: 3, detail: 'files in remote storage are not fetched for this operation (and 2 more)' })).toBe(
      '3 files only in remote storage could not be fetched: this kind of request does not fetch such files',
    );
    expect(issueWords({ kind: 'remote_unavailable', files: 0, detail: '2 catalog(s) of remote files could not be read; the files they list are unknown' })).toBe(
      'the files in remote storage could not be listed',
    );
    expect(issueWords({ kind: 'remote_unavailable', files: 1, detail: "the call's remote files (9 bytes) exceed the read cache (4 bytes)" })).toBe(
      "1 file only in remote storage could not be fetched: the remote files of this request are larger than the agent's read cache",
    );
    expect(issueWords({ kind: 'budget', detail: 'the walk stopped at its budget; `next` continues it' })).toBe('the walk ended at its time budget');
    const uncounted = { kind: 'uncounted' as const, section: 'values' as const, key: 'attributes.user.id', records: 48211, files: 3 };
    // Its files are a lower bound over calls.
    expect(issueWords(uncounted, 'attributes.user.id')).toBe(
      '48,211 records in at least 3 files could not be counted by user.id: the field has too many values there',
    );
    expect(issueWords(uncounted, 'attributes.other')).toBeNull();
    expect(issueWords({ kind: 'budget' })).toBe('the walk ended at its time budget');
  });
});

describe('issues that say what they cover', () => {
  it('names the scope, and uses one plural helper', async () => {
    const { plural, scopedIssueLines } = await import('./coverage');
    expect([plural(1, 'row'), plural(2, 'row'), plural(1286, 'record')]).toEqual(['1 row', '2 rows', '1,286 records']);
    const issues = [{ kind: 'remote_unavailable' as const, files: 13 }, { kind: 'uncounted' as const, section: 'values' as const, key: 'a', records: 1, files: 1 }];
    expect(scopedIssueLines(issues, 'counted', 'b')).toEqual(['In the counted range: 13 files only in remote storage could not be fetched']);
    expect(scopedIssueLines([{ kind: 'remote_unavailable', files: 1 }], 'listed')).toEqual([
      'Among the files the list has read: 1 file only in remote storage could not be fetched',
    ]);
  });
});
