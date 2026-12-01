// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { announce } from '../state/announce';
import { LiveRegion } from './LiveRegion';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe('the live region', () => {
  it('says what features announce, and a repeated message again', async () => {
    const el = document.createElement('div');
    const root = createRoot(el);
    await act(async () => root.render(<LiveRegion />));
    const region = () => el.querySelector('[aria-live="polite"]')!.textContent ?? '';
    await act(async () => announce('Counted all 90 days'));
    const first = region();
    expect(first.replace('​', '')).toBe('Counted all 90 days');
    await act(async () => announce('Counted all 90 days'));
    expect(region()).not.toBe(first);
    expect(region().replace('​', '')).toBe('Counted all 90 days');
    await act(async () => root.unmount());
  });
});

describe('confirmations', () => {
  it('show as a toast that takes no room, said politely, and go away', async () => {
    const { notify } = await import('../state/announce');
    vi.useFakeTimers();
    const el = document.createElement('div');
    const root = createRoot(el);
    await act(async () => root.render(<LiveRegion />));
    await act(async () => notify('Link copied', 1000));
    expect(el.querySelector('[data-testid=toasts]')!.textContent).toBe('Link copied');
    expect(el.querySelector('[aria-live="polite"]')!.textContent?.replace('​', '')).toBe('Link copied');
    await act(async () => vi.advanceTimersByTime(1001));
    expect(el.querySelector('[data-testid=toasts]')!.textContent).toBe('');
    vi.useRealTimers();
    await act(async () => root.unmount());
  });
});
