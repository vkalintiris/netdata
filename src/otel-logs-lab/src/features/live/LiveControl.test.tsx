// @vitest-environment jsdom
// The live control in a DOM emulation: its states (also narrow), the words of the list's top line and of the
// info mark, the P key and its entry in the registry, and the wiring to `paused`, the frozen time and the
// list's top line.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import type { Transport } from '../../api/client';
import { PartsEnvProvider } from '../../api/useParts';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { registeredShortcuts } from '../../state/keys';
import { liveFreeze } from '../../state/live';
import { StatsProvider } from '../../state/stats';
import { addressStore } from '../../state/store';
import { listHandle } from '../list';
import { LiveControl, LiveView, isPauseKey, topLineOf, type LiveViewProps } from './LiveControl';
import type { LiveSnapshot } from './poller';
import { hasServiceCondition } from './adapters';
import { helpWords, rateWords, topLineWords } from './words';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  window.matchMedia ??= ((q: string) => ({ matches: false, media: q, addEventListener() {}, removeEventListener() {} })) as unknown as typeof window.matchMedia;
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
  mode: 'all',
  rate: 0.5,
  waiting: 0,
  upToDateAt: Date.UTC(2026, 10, 30, 20, 6, 10),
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

const asOf = (ms: number) => new Date(ms).toISOString().slice(11, 19);

function props(p: Partial<LiveViewProps> = {}): LiveViewProps {
  return { notLive: null, live: true, narrow: false, lastNew: 0, unfiltered: true, onToggle: () => {}, ...p };
}

describe('the words', () => {
  it('fills the top line in every state, always saying something while live', () => {
    // Nothing arrived yet (a node where nothing is written): the line says so.
    expect(topLineWords(SNAP, asOf)).toEqual({ text: 'Up to date as of 20:06:10 · no new lines yet' });
    expect(topLineWords({ ...SNAP, delivered: 5 }, asOf)).toEqual({ text: 'Up to date as of 20:06:10' });
    expect(topLineWords({ ...SNAP, waiting: 1 }, asOf)).toEqual({ text: '1 new line', action: 'show' });
    expect(topLineWords({ ...SNAP, waiting: 1234 }, asOf)).toEqual({ text: '1,234 new lines', action: 'show' });
    expect(topLineWords({ ...SNAP, mode: 'head', rate: 1234 }, asOf)).toEqual({
      text: 'about 1,230 lines a second: showing the newest 500 at each update; add a filter to follow every line',
    });
    expect(topLineWords({ ...SNAP, mode: 'head', rate: 300, waiting: 900 }, asOf)?.action).toBe('show');
    // Under a filter it does not ask for one.
    expect(topLineWords({ ...SNAP, mode: 'head', rate: 1234 }, asOf, true)?.text).toBe('about 1,230 lines a second: showing the newest 500 at each update; a narrower filter follows every line');
    expect(topLineWords({ ...SNAP, phase: 'busy' }, asOf)).toEqual({ text: 'Live: the plugin is busy; asking again' });
    expect(topLineWords({ ...SNAP, phase: 'failing', message: 'HTTP 500', intervalMs: 60_000 }, asOf)).toEqual({
      text: 'Live: updates fail. HTTP 500. Trying every 60 s.',
      failed: true,
      action: 'retry',
    });
    expect(topLineWords({ ...SNAP, phase: 'polling', notice: '5 minutes without updates; showing now' }, asOf)?.text).toBe('5 minutes without updates; showing now');
    expect(topLineWords({ ...SNAP, phase: 'starting', upToDateAt: null }, asOf)?.text).toBe('Live: waiting for the newest lines');
    expect(topLineWords({ ...SNAP, phase: 'off' }, asOf)).toBe(null);
    expect(rateWords(4.4)).toBe('about 4 lines a second');
    expect(rateWords(1)).toBe('about 1 line a second');
  });

  it('binds the top line actions', () => {
    let shown = 0;
    let retried = 0;
    topLineOf({ ...SNAP, waiting: 2 }, asOf, () => shown++, () => retried++)!.action!.run();
    topLineOf({ ...SNAP, phase: 'failing', message: 'x' }, asOf, () => shown++, () => retried++)!.action!.run();
    expect([shown, retried]).toEqual([1, 1]);
  });

  it('explains live behind the info mark, with the cost only when following every service', () => {
    expect(helpWords(true)).toHaveLength(3);
    expect(helpWords(false)).toHaveLength(2);
    expect(helpWords(true).join(' ')).toMatch(/more than a minute after its own time is not added while live; "Refresh" shows it/);
    expect(helpWords(true)[2]).toMatch(/^Following every service makes the agent read the newest lines of all services/);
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
  it('shows live as a dot with its word, an info mark, and a polite announcement', async () => {
    await render(<LiveView {...props({ lastNew: 2 })} />);
    expect(q('live-toggle')!.getAttribute('aria-pressed')).toBe('true');
    expect(q('live-word')!.textContent).toBe('Live');
    expect(q('live-word')!.className).not.toMatch(/sr-only/);
    expect(el!.querySelector('[aria-label="About live"]')).not.toBe(null);
    expect(q('live-announce')!.getAttribute('aria-live')).toBe('polite');
    expect(q('live-announce')!.textContent).toBe('2 new lines');
    // Nothing about the cost or the status is on the page itself.
    expect(el!.textContent).not.toMatch(/services|every 2 s/);
  });

  it('in high-rate mode announces the mode, as the list\'s top line says it, not a page\'s rows as new lines', async () => {
    await render(<LiveView {...props({ lastNew: 500, mode: 'head' })} />);
    expect(q('live-announce')!.textContent).toBe('Many new lines: showing the newest 500 at each update');
    expect(el!.textContent).not.toMatch(/500 new lines/);
  });

  it('in the services view says that the counts are followed, not lines', async () => {
    await render(<LiveView {...props({ follows: 'counts' })} />);
    expect(q('live-toggle')!.getAttribute('aria-label')).toBe('Live: the counts follow new records. Press to pause (P).');
    expect(helpWords(false, 'counts')[0]).toBe('While live, the records and errors of each service are counted again every few seconds, up to now.');
  });

  it('on a narrow window keeps the words for screen readers only', async () => {
    await render(<LiveView {...props({ narrow: true, live: false })} />);
    expect(q('live-word')!.textContent).toBe('Paused');
    expect(q('live-word')!.className).toMatch(/sr-only/);
    expect(q('live-toggle')!.getAttribute('aria-pressed')).toBe('false');
  });

  it('says why live is not possible', async () => {
    await render(<LiveView {...props({ notLive: 'absolute' })} />);
    expect(q('live-off')!.textContent).toMatch(/^Not live: the range is fixed/);
    expect(q('live-toggle')).toBe(null);
    await act(async () =>
      root!.render(
        <TooltipProvider>
          <LiveView {...props({ notLive: 'oldest' })} />
        </TooltipProvider>,
      ),
    );
    expect(q('live-off')!.textContent).toMatch(/^Not live: oldest first/);
  });
});

describe('the control on the page', () => {
  it('toggles `paused` by button and key, registers P, freezes the fields, gives back the top line, and asks no rows without a list', async () => {
    let calls = 0;
    const transport: Transport = () => {
      calls++;
      return new Promise(() => {});
    };
    window.history.replaceState(null, '', '/?range=15m');
    await render(
      <PartsEnvProvider env={{ transport }}>
        <StatsProvider>
          <LiveControl />
        </StatsProvider>
      </PartsEnvProvider>,
    );
    expect(q('live-word')!.textContent).toBe('Live');
    expect(registeredShortcuts().some((s) => s.keys.includes('p') && s.scope === 'page')).toBe(true);
    expect(liveFreeze.get()).not.toBe(null);
    expect(listHandle.topLine()?.text).toBe('Live: waiting for the newest lines');
    await act(async () => (q('live-toggle') as HTMLButtonElement).click());
    expect(addressStore().get().address.paused).toBe(true);
    expect(liveFreeze.get()).toBe(null);
    expect(listHandle.topLine()).toBe(null);
    await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'p' })));
    expect(addressStore().get().address.paused).toBe(false);
    expect(liveFreeze.get()).not.toBe(null);
    await act(async () => addressStore().set('list', { order: 'oldest' }));
    expect(q('live-off')!.textContent).toMatch(/^Not live: oldest first/);
    expect(liveFreeze.get()).toBe(null);
    expect(calls).toBe(0);
    await act(async () => root!.unmount());
    root = null;
    expect(registeredShortcuts().some((s) => s.keys.includes('p'))).toBe(false);
    expect(listHandle.topLine()).toBe(null);
  });
});
