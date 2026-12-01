// @vitest-environment jsdom
// The live control in a DOM emulation: its states, the words, the P key, the cost line, and the wiring to
// the address (`paused`) and to the fields' frozen time.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import type { Transport } from '../../api/client';
import { PartsEnvProvider } from '../../api/useParts';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { liveFreeze } from '../../state/live';
import { addressStore } from '../../state/store';
import { LiveControl, LiveView, isPauseKey, type LiveViewProps } from './LiveControl';
import type { LiveSnapshot } from './poller';
import { COST_WORDS, announceWords, controlTitle, newLinesWords, statusWords } from './words';
import { hasServiceCondition } from './adapters';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

let root: Root | null = null;
let el: HTMLElement | null = null;

async function render(node: React.ReactNode) {
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () => root!.render(<TooltipProvider>{node}</TooltipProvider>));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el?.remove();
  el = null;
  root = null;
});

const q = (id: string) => el!.querySelector(`[data-testid="${id}"]`);

const SNAP: LiveSnapshot = {
  phase: 'waiting',
  buffered: 0,
  many: false,
  intervalMs: 2000,
  lastTookMs: 40,
  failures: 0,
  message: null,
  notice: null,
  lastNew: 0,
  polls: 1,
  requests: 1,
  delivered: 0,
};

function props(p: Partial<LiveViewProps> = {}): LiveViewProps {
  return { notLive: null, live: true, snap: SNAP, chartAsOf: '14:03:10', showCost: true, onToggle: () => {}, onShowNew: () => {}, ...p };
}

describe('the words', () => {
  it('names each state', () => {
    expect(statusWords(SNAP, '14:03:10')).toBe('new lines every 2 s · chart as of 14:03:10');
    expect(statusWords({ ...SNAP, intervalMs: 7500 }, '14:03:10')).toBe('new lines every 8 s (5 × the last answer) · chart as of 14:03:10');
    expect(statusWords({ ...SNAP, phase: 'busy' }, '')).toBe('the plugin is busy; asking again');
    expect(statusWords({ ...SNAP, phase: 'failing', message: 'HTTP 500', intervalMs: 60_000 }, '')).toBe('polls fail (HTTP 500); trying every 60 s');
    expect(statusWords({ ...SNAP, phase: 'behind' }, '')).toBe('too many new lines to follow');
    expect(newLinesWords({ buffered: 0, many: false })).toBe(null);
    expect(newLinesWords({ buffered: 1, many: false })).toBe('1 new line');
    expect(newLinesWords({ buffered: 1234, many: false })).toBe('1,234 new lines');
    expect(newLinesWords({ buffered: 0, many: true })).toBe('many new lines: jump to newest');
    expect(announceWords(3)).toBe('3 new lines');
    expect(controlTitle(true)).toMatch(/more than 1 minute late show after a refresh/);
  });

  it('knows a condition that narrows the streams read', () => {
    const svc = 'resource.attributes.service.name';
    expect(hasServiceCondition([])).toBe(false);
    expect(hasServiceCondition([{ key: svc, op: 'in', values: ['checkout'] }])).toBe(true);
    expect(hasServiceCondition([{ key: svc, op: 'not_in', values: ['checkout'] }])).toBe(false);
    expect(hasServiceCondition([{ key: svc, op: 'in', values: [null] }])).toBe(false);
    expect(hasServiceCondition([{ key: 'resource.attributes.service.namespace', op: 'in', values: ['shop'] }])).toBe(true);
  });

  it('takes P as the pause key only outside text entry and without modifiers', () => {
    const input = document.createElement('input');
    const base = { key: 'p', ctrlKey: false, metaKey: false, altKey: false, defaultPrevented: false, target: document.body };
    expect(isPauseKey(base)).toBe(true);
    expect(isPauseKey({ ...base, key: 'P' })).toBe(true);
    expect(isPauseKey({ ...base, target: input })).toBe(false);
    expect(isPauseKey({ ...base, ctrlKey: true })).toBe(false);
    expect(isPauseKey({ ...base, key: 'o' })).toBe(false);
  });
});

describe('the view', () => {
  it('shows live with its status, the cost line and a polite announcement', async () => {
    await render(<LiveView {...props({ snap: { ...SNAP, lastNew: 2 } })} />);
    expect(q('live-toggle')!.textContent).toBe('Live');
    expect(q('live-toggle')!.getAttribute('aria-pressed')).toBe('true');
    expect(q('live-status')!.textContent).toMatch(/every 2 s/);
    expect(q('live-cost')!.textContent).toBe(COST_WORDS);
    expect(q('live-announce')!.getAttribute('aria-live')).toBe('polite');
    expect(q('live-announce')!.textContent).toBe('2 new lines');
    expect(q('live-new')).toBe(null);
  });

  it('shows paused, why live is not possible, waiting rows and a notice', async () => {
    let clicked = 0;
    await render(<LiveView {...props({ live: false, showCost: false, snap: { ...SNAP, phase: 'off', buffered: 12, notice: '5 minutes without updates; showing now' }, onShowNew: () => clicked++ })} />);
    expect(q('live-toggle')!.textContent).toBe('||Paused');
    expect(q('live-toggle')!.getAttribute('aria-pressed')).toBe('false');
    expect(q('live-status')).toBe(null);
    expect(q('live-cost')).toBe(null);
    expect(q('live-notice')!.textContent).toBe('5 minutes without updates; showing now');
    await act(async () => (q('live-new') as HTMLButtonElement).click());
    expect(clicked).toBe(1);
    await act(async () => root!.render(<TooltipProvider><LiveView {...props({ notLive: 'absolute' })} /></TooltipProvider>));
    expect(q('live-off')!.textContent).toBe('Not live: the range is fixed');
    expect(q('live-toggle')).toBe(null);
    await act(async () => root!.render(<TooltipProvider><LiveView {...props({ notLive: 'oldest' })} /></TooltipProvider>));
    expect(q('live-off')!.textContent).toBe('Not live: oldest first');
  });
});

describe('the control on the page', () => {
  it('toggles `paused` by button and key, freezes the fields while live, and asks nothing without a list', async () => {
    let calls = 0;
    const transport: Transport = () => {
      calls++;
      return new Promise(() => {});
    };
    window.history.replaceState(null, '', '/?range=15m');
    await render(
      <PartsEnvProvider env={{ transport }}>
        <LiveControl />
      </PartsEnvProvider>,
    );
    expect(q('live-toggle')!.textContent).toBe('Live');
    expect(liveFreeze.get()).not.toBe(null);
    await act(async () => (q('live-toggle') as HTMLButtonElement).click());
    expect(addressStore().get().address.paused).toBe(true);
    expect(new URLSearchParams(window.location.search).get('paused')).not.toBe(null);
    expect(liveFreeze.get()).toBe(null);
    await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'p' })));
    expect(addressStore().get().address.paused).toBe(false);
    expect(liveFreeze.get()).not.toBe(null);
    await act(async () => addressStore().set('list', { order: 'oldest' }));
    expect(q('live-off')!.textContent).toBe('Not live: oldest first');
    expect(liveFreeze.get()).toBe(null);
    expect(calls).toBe(0);
  });
});
