// @vitest-environment jsdom
// A timeline whose extra conditions cannot be combined with the page's is a developer's mistake: in
// development the hook throws with the words a production page shows on the failed section.

import { act, Component, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import type { Transport } from '../api/client';
import { SettledCache } from '../api/parts';
import { PartsEnvProvider } from '../api/useParts';
import { StatsProvider, useStatsTimeline } from './stats';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

class Catch extends Component<{ children: ReactNode; onError: (e: Error) => void }, { failed: boolean }> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(e: Error) {
    this.props.onError(e);
  }
  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

describe('extra conditions that cannot be combined', () => {
  it('throw in development, with the words of the failed section', async () => {
    window.history.replaceState(null, '', '/?v=1&range=15m&w=contains,body,timeout');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const transport = (async () => {
      throw new Error('nothing is asked');
    }) as unknown as Transport;
    function Probe() {
      useStatsTimeline({ step: 60, origin: 0 }, [{ key: 'body', op: 'contains', value: 'error' }]);
      return null;
    }
    const errors: Error[] = [];
    const quiet = vi.spyOn(console, 'error').mockImplementation(() => {});
    const el = document.createElement('div');
    const root = createRoot(el);
    await act(async () =>
      root.render(
        <PartsEnvProvider env={{ transport, cache: new SettledCache() }}>
          <StatsProvider>
            <Catch onError={(e) => errors.push(e)}>
              <Probe />
            </Catch>
          </StatsProvider>
        </PartsEnvProvider>,
      ),
    );
    quiet.mockRestore();
    expect(errors.map((e) => e.message)).toEqual([
      'useStatsTimeline: This count cannot be made: two `contains` conditions on `body` cannot be combined into one. Extra conditions of the `contains` and `regex` families are not supported.',
    ]);
    await act(async () => root.unmount());
  });
});
