// @vitest-environment jsdom
// The hook never hands a component an older question's answer, not even for one render.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Transport } from './client';
import { SettledCache, questionKey, statsSpec } from './parts';
import { PartsEnvProvider, useParts } from './useParts';
import type { Requests, StatsAnswer } from './wire';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const request = (before: number): Requests['stats'] => ({ op: 'stats', query: { after: 1000, before, where: [] }, timeline: { step: 100, origin: 0 } });

const answer = (count: number): StatsAnswer => ({
  timeline: { step: 100, origin: 0, buckets: [{ start: 1000, end: 1100, count }] },
  status: { complete: true, covered: { after: 1000, before: 1100 }, settled_before: 0 },
});

let root: Root;
let el: HTMLElement;
beforeEach(() => {
  el = document.createElement('div');
  root = createRoot(el);
});
afterEach(() => act(() => root.unmount()));

describe('useParts', () => {
  it('shows nothing of the old question after a change, and drops its late answer', async () => {
    const pending: { request: Requests['stats']; resolve: (a: StatsAnswer) => void; signal: AbortSignal }[] = [];
    const transport = ((_op: string, req: Requests['stats'], signal: AbortSignal) =>
      new Promise((resolve) => pending.push({ request: req, resolve, signal }))) as unknown as Transport;
    const seen: { asked: string; shown: string | null; total: number | null }[] = [];

    function Probe({ req }: { req: Requests['stats'] }) {
      const v = useParts(statsSpec, req);
      seen.push({ asked: questionKey('stats', req), shown: v.key, total: v.data?.timeline?.buckets[0]?.count ?? null });
      return null;
    }
    const env = { transport, cache: new SettledCache() };
    const render = (req: Requests['stats']) =>
      act(() =>
        root.render(
          <PartsEnvProvider env={env}>
            <Probe req={req} />
          </PartsEnvProvider>,
        ),
      );

    await render(request(1100));
    await act(async () => pending[0]!.resolve(answer(7)));
    expect(seen[seen.length - 1]).toMatchObject({ total: 7 });

    // A second question, whose first answer is late: the old answer must not show meanwhile.
    await render(request(1200));
    await render(request(1300));
    expect(pending[1]!.signal.aborted).toBe(true);
    await act(async () => pending[1]!.resolve(answer(99)));
    await act(async () => pending[2]!.resolve(answer(3)));

    const afterChange = seen.slice(seen.findIndex((s) => s.asked === questionKey('stats', request(1200))));
    for (const s of afterChange) {
      expect(s.shown).toBe(s.asked);
      expect(s.total === 7 || s.total === 99).toBe(false);
    }
    expect(seen[seen.length - 1]).toMatchObject({ asked: questionKey('stats', request(1300)), total: 3 });
  });
});
