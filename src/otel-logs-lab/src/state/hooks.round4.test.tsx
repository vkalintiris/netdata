// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import type { Transport } from '../api/client';
import { SettledCache } from '../api/parts';
import { PartsEnvProvider } from '../api/useParts';
import type { RowsRequest, StatsRequest } from '../api/wire';
import { useNewestRecord, type Newest } from './newest';
import { StatsProvider, useQuestionTotal, type QuestionTotal } from './stats';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const status = { complete: true, covered: { after: 0, before: 1 }, settled_before: 0 };

async function mount(transport: Transport, node: React.ReactNode) {
  const el = document.createElement('div');
  const root = createRoot(el);
  await act(async () => root.render(<PartsEnvProvider env={{ transport, cache: new SettledCache() }}>{node}</PartsEnvProvider>));
  await act(async () => new Promise((r) => setTimeout(r, 0)));
  return () => act(async () => root.unmount());
}

describe('hooks of round 4', () => {
  it('asks for the newest record only when active: one rows call over all time, limit 1, newest first', async () => {
    window.history.replaceState(null, '', '/?v=1&range=15m');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const asked: RowsRequest[] = [];
    let rows: unknown[] = [];
    const transport = (async (_op: string, req: RowsRequest) => {
      asked.push(req);
      return { rows, resources: [[]], scopes: [{ name: '', version: '', attributes: [] }], status };
    }) as unknown as Transport;
    let seen: Newest | null = null;
    function Probe({ active }: { active: boolean }) {
      seen = useNewestRecord(active);
      return null;
    }
    let unmount = await mount(transport, <Probe active={false} />);
    expect(asked).toEqual([]);
    expect(seen).toEqual({ state: 'unknown' });
    await unmount();
    unmount = await mount(transport, <Probe active />);
    expect(asked).toHaveLength(1);
    expect(asked[0]).toMatchObject({ op: 'rows', query: { after: 1, where: [] }, limit: 1, direction: 'backward' });
    expect(seen).toEqual({ state: 'never' });
    await unmount();
    rows = [{ id: 'a', t: '1700000000123456789', t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [] }];
    unmount = await mount(transport, <Probe active />);
    expect(seen).toEqual({ state: 'found', t: '1700000000123456789' });
    await unmount();
  });

  it('gives the question total without a visible section', async () => {
    window.history.replaceState(null, '', '/?v=1&range=1795761296-1796020497');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const asked: StatsRequest[] = [];
    const transport = (async (_op: string, req: StatsRequest) => {
      asked.push(req);
      return { status, timeline: { ...req.timeline!, buckets: [{ start: req.query.after, end: req.query.after + 10, count: 12 }] } };
    }) as unknown as Transport;
    let seen: QuestionTotal | null = null;
    function Probe() {
      seen = useQuestionTotal();
      return null;
    }
    const unmount = await mount(
      transport,
      <StatsProvider>
        <Probe />
      </StatsProvider>,
    );
    await act(async () => new Promise((r) => setTimeout(r, 10)));
    expect(asked).toHaveLength(1);
    expect(asked[0]!.values).toBeUndefined();
    expect(seen).toMatchObject({ total: 12, done: true });
    await unmount();
  });
});
