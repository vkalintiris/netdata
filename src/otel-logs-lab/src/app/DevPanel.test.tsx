// @vitest-environment jsdom
// The development panel is not on the page when an agent answers; the colours follow another tab's change.

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterAll, describe, expect, it } from 'vitest';
import { callFunction, configureClient } from '../api/client';
import { DevPanel } from './DevPanel';
import { onStorage, useThemeChoice } from './theme';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

afterAll(() => configureClient({ fetch: (...a) => globalThis.fetch(...a) }));

const answer = (header: string) => async () =>
  new Response(JSON.stringify({ fields: [], services: 0, matched: 0, truncated: false, status: { complete: true, covered: null, settled_before: 0, searched: [], issues: [] } }), {
    status: 200,
    headers: { 'content-type': 'application/json', [header]: '1' },
  });

describe('the development panel', () => {
  it('shows the fake switches for the fake plugin and nothing when an agent answers', async () => {
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    configureClient({ fetch: answer('x-lab-fake') });
    await act(async () => void (await callFunction('fields', { op: 'fields', after: 1, before: 2, limit: 1 })));
    await act(async () => root.render(<DevPanel />));
    expect(el.querySelector('[data-testid=dev-panel]')).not.toBeNull();
    configureClient({ fetch: answer('x-lab-token') });
    await act(async () => void (await callFunction('fields', { op: 'fields', after: 1, before: 2, limit: 1 })));
    expect(el.innerHTML).toBe('');
    await act(async () => root.unmount());
    el.remove();
  });
});

describe('the colours across tabs', () => {
  it('follows a choice another tab stored', async () => {
    const el = document.createElement('div');
    const root = createRoot(el);
    let seen = '';
    function Probe() {
      seen = useThemeChoice()[0];
      return null;
    }
    localStorage.removeItem('otel-logs-lab.theme');
    await act(async () => root.render(<Probe />));
    const before = seen;
    localStorage.setItem('otel-logs-lab.theme', before === 'dark' ? 'light' : 'dark');
    await act(async () => window.dispatchEvent(new StorageEvent('storage', { key: 'otel-logs-lab.theme' })));
    expect(seen).toBe(before === 'dark' ? 'light' : 'dark');
    localStorage.removeItem('otel-logs-lab.theme');
    await act(async () => onStorage({ key: 'otel-logs-lab.theme' }));
    expect(seen).toBe('system');
    await act(async () => root.unmount());
  });
});
