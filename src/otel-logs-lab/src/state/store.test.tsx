// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import { addressStore, useAddressParam, useOwnParams } from './store';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe('reading some parameters', () => {
  it('re-renders a reader only when its parameters change', async () => {
    window.history.replaceState(null, '', '/?v=1&range=15m');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const renders = { rec: 0, record: 0 };
    function Rec() {
      useAddressParam('rec');
      renders.rec++;
      return null;
    }
    function Record() {
      useOwnParams('record');
      renders.record++;
      return null;
    }
    const el = document.createElement('div');
    const root = createRoot(el);
    await act(async () =>
      root.render(
        <>
          <Rec />
          <Record />
        </>,
      ),
    );
    const before = { ...renders };
    await act(async () => addressStore().set('list', { anchor: 't:1' }));
    await act(async () => addressStore().set('query', { q: 'x' }));
    expect(renders).toEqual(before);
    await act(async () => addressStore().set('record', { rec: 'r1' }));
    expect(renders).toEqual({ rec: before.rec + 1, record: before.record + 1 });
    await act(async () => root.unmount());
  });
});
