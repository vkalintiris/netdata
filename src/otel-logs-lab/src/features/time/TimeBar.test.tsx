// @vitest-environment jsdom
// The time bar in a DOM emulation: the range panel, "go to time", the zone, and the range as a history step.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { addressStore } from '../../state/store';
import { GoToPanel, initialText } from './GoToPanel';
import { RangePanel } from './RangePanel';
import { TimeBar } from './TimeBar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 6, 34, 56, 789);
const T = Math.floor(NOW / 1000);
const W = { after: T + 1 - 3600, before: T + 1 };

beforeAll(() => {
  // Radix's popper measures its content.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

let root: Root | null = null;
let el: HTMLElement;

async function render(node: React.ReactNode) {
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () => root!.render(<TooltipProvider>{node}</TooltipProvider>));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  root = null;
});

const byText = (text: string, scope: ParentNode = document) =>
  [...scope.querySelectorAll('button')].find((b) => b.textContent?.trim() === text) as HTMLButtonElement;

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function click(b: HTMLElement) {
  await act(async () => b.click());
}

async function submit(input: HTMLInputElement) {
  await act(async () => input.form!.requestSubmit());
}

describe('RangePanel', () => {
  it('picks a preset, a typed span and an absolute range', async () => {
    const onPick = vi.fn();
    await render(<RangePanel range={{ kind: 'relative', seconds: 3600 }} window={W} zone="utc" onPick={onPick} />);
    expect(byText('Last 1 hour').getAttribute('aria-pressed')).toBe('true');
    await click(byText('Last 90 days'));
    expect(onPick).toHaveBeenLastCalledWith({ kind: 'relative', seconds: 90 * 86400 });

    const span = el.querySelector('#range-span') as HTMLInputElement;
    await type(span, '3x');
    await submit(span);
    expect(el.querySelector('[role=alert]')?.textContent).toBe('Write a number and a unit: 90m, 3h, 2d, or 45 minutes.');
    await type(span, '90m');
    await submit(span);
    expect(onPick).toHaveBeenLastCalledWith({ kind: 'relative', seconds: 5400 });

    const from = el.querySelector('input[aria-label="From (UTC)"]') as HTMLInputElement;
    const to = el.querySelector('input[aria-label="To (UTC)"]') as HTMLInputElement;
    // Prefilled with the current window, in the zone of display.
    expect([from.value, to.value]).toEqual(['2026-11-30 05:34:57', '2026-11-30 06:34:57']);
    await type(from, '2026-11-29 00:00:00');
    await type(to, '2026-11-30 00:00:00');
    await submit(to);
    expect(onPick).toHaveBeenLastCalledWith({ kind: 'absolute', after: Date.UTC(2026, 10, 29) / 1000, before: Date.UTC(2026, 10, 30) / 1000 });
  });
});

describe('GoToPanel', () => {
  it('opens the list inside the range and offers to widen outside it', async () => {
    const go = { open: vi.fn(), widen: vi.fn() };
    const range = { kind: 'relative', seconds: 3600 } as const;
    await render(<GoToPanel range={range} window={W} zone="utc" nowMs={NOW} go={go} />);
    const input = el.querySelector('#goto-time') as HTMLInputElement;

    await type(input, '2026-11-30 06:00:00.25');
    await submit(input);
    expect(go.open).toHaveBeenCalledWith(`t:${Date.UTC(2026, 10, 30, 6) / 1000}250000000`);

    await type(input, '2026-11-30 04:00:00');
    await submit(input);
    expect(el.querySelector('[data-testid=goto-refusal]')?.textContent).toContain('2026-11-30 04:00:00 UTC is before the start of the range.');
    await click(byText('Widen the range to include it'));
    const t = Date.UTC(2026, 10, 30, 4) / 1000;
    expect(go.widen).toHaveBeenCalledWith({ kind: 'relative', seconds: 9360 }, `t:${t}000000000`);

    await type(input, '2026-12-01 00:00:00');
    await submit(input);
    expect(el.querySelector('[data-testid=goto-refusal]')?.textContent).toContain('It is in the future');
  });
});

describe('TimeBar', () => {
  it('while live names a relative range without its frozen times', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&zone=utc`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    await render(<TimeBar />);
    const box = el.querySelector('[data-testid=range-button]')!;
    expect([el.querySelector('[data-testid=window]'), box.getAttribute('aria-label')]).toEqual([null, 'Range: Last 1 hour, following live. Change the range']);
    await act(async () => addressStore().set('live', { paused: true }));
    expect(el.querySelector('[data-testid=window]')?.textContent).toBe('2026-11-30 05:34:57 to 06:34:57 UTC');
  });

  it('writes the range as a history step that Back undoes, and the zone without one', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&paused=1`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    await render(<TimeBar />);
    const steps = window.history.length;

    await click(byText('UTC'));
    expect(new URLSearchParams(location.search).get('zone')).toBe('utc');
    expect(window.history.length).toBe(steps);

    await click(el.querySelector('[data-testid=range-button]') as HTMLElement);
    await click(byText('Last 6 hours', document.querySelector('[data-testid=range-panel]')!));
    expect(new URLSearchParams(location.search).get('range')).toBe('6h');
    expect(window.history.length).toBe(steps + 1);
    expect(el.querySelector('[data-testid=range-button]')?.textContent).toContain('Last 6 hours');
    expect(el.querySelector('[data-testid=window]')?.textContent).toBe('2026-11-30 00:34:57 to 06:34:57 UTC');

    await act(async () => {
      const popped = new Promise((r) => window.addEventListener('popstate', r, { once: true }));
      window.history.back();
      await popped;
    });
    expect(addressStore().get().address.range).toEqual({ kind: 'relative', seconds: 3600 });
    expect(el.querySelector('[data-testid=range-button]')?.textContent).toContain('Last 1 hour');
  });

  it('goes to a time inside the range by writing the list anchor', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&zone=utc`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    await render(<TimeBar />);
    await click(byText('Go to time'));
    const input = document.querySelector('#goto-time') as HTMLInputElement;
    await type(input, '2026-11-30 06:30:00');
    await submit(input);
    expect(addressStore().get().address.anchor).toBe(`t:${Date.UTC(2026, 10, 30, 6, 30) / 1000}000000000`);
    expect(document.querySelector('[data-testid=goto-panel]')).toBeNull();
    // It opens again with the time the list stands at.
    await click(byText('Go to time'));
    expect((document.querySelector('#goto-time') as HTMLInputElement).value).toBe('2026-11-30 06:30:00');
  });

  it('opens with the anchor time, else with the last time typed in this tab', () => {
    const none = () => null;
    sessionStorage.removeItem('otel-logs-lab.goto.last');
    expect(initialText(null, 'utc', none)).toBe('');
    sessionStorage.setItem('otel-logs-lab.goto.last', '2026-11-30 01:02:03');
    expect(initialText(null, 'utc', none)).toBe('2026-11-30 01:02:03');
    const ms = Date.UTC(2026, 10, 30, 6, 30, 1, 250);
    expect(initialText(`t:${ms}000000`, 'utc', none)).toBe('2026-11-30 06:30:01.250');
    expect(initialText('row-a', 'utc', (id) => (id === 'row-a' ? `${ms}000007` : null))).toBe('2026-11-30 06:30:01.250000007');
    expect(initialText('row-b', 'utc', none)).toBe('2026-11-30 01:02:03');
    sessionStorage.removeItem('otel-logs-lab.goto.last');
  });

  it('widens the range for an instant before it, as one history step with the anchor', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&zone=utc`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    await render(<TimeBar />);
    const push = vi.spyOn(window.history, 'pushState');
    await click(byText('Go to time'));
    const input = document.querySelector('#goto-time') as HTMLInputElement;
    await type(input, '2026-11-30 03:00:00');
    await submit(input);
    await click(byText('Widen the range to include it'));
    const a = addressStore().get().address;
    expect([a.range, a.anchor, push.mock.calls.length]).toEqual([
      { kind: 'relative', seconds: 12960 },
      `t:${Date.UTC(2026, 10, 30, 3) / 1000}000000000`,
      1,
    ]);
    push.mockRestore();
  });

  it('offers the presets in the bar and keeps Refresh in place, disabled for an absolute range', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}&zone=utc`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    await render(<TimeBar />);
    const presets = el.querySelector('[data-testid=inline-presets]')!;
    await click(presets.querySelector('[aria-label="Last 2 hours"]') as HTMLElement);
    expect(addressStore().get().address.range).toEqual({ kind: 'relative', seconds: 7200 });
    expect(byText('Refresh', el).disabled).toBe(false);
    await act(async () => addressStore().set('time', { range: { kind: 'absolute', after: T - 60, before: T } }));
    expect(byText('Refresh', el).disabled).toBe(true);
    const box = el.querySelector('[data-testid=range-button]')!;
    // The whole range is said to screen readers always, and shown on hover only when the box cuts it.
    expect([box.getAttribute('aria-label'), box.getAttribute('title')]).toEqual(['Range: 2026-11-30 06:33:56 to 06:34:56 UTC. Change the range', null]);
  });
});
