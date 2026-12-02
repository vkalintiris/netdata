// The controller around a run that throws: the page must not be left with a download that runs for ever.

import { describe, expect, it } from 'vitest';
import type { Transport } from '../../api/client';
import { DownloadController } from './controller';
import type { DownloadSpec } from './run';
import type { Sink } from './sinks';

const never: Transport = (() => new Promise(() => {})) as never;

function sink(): Sink & { closed: number } {
  return {
    kind: 'memory',
    name: 'x.csv',
    closed: 0,
    async write() {},
    async close() {
      this.closed++;
    },
  };
}

describe('the download controller', () => {
  it('ends as failed, closes the file and can start again when the run throws unexpectedly', async () => {
    const c = new DownloadController();
    // A spec the run cannot read: the header's columns are missing.
    const broken = { query: { after: 0, before: 1, where: [] }, direction: 'backward', format: 'csv', columns: null, exact: false, total: null, rows: null } as unknown as DownloadSpec;
    const s = sink();
    await c.start(broken, s, never);
    const state = c.get();
    expect(state.kind).toBe('ended');
    expect(state.kind === 'ended' && state.end.kind).toBe('failed');
    expect(s.closed).toBe(1);
    c.reset();
    expect(c.get().kind).toBe('idle');
  });
});
