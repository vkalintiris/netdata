// @vitest-environment jsdom
// The query bar in a DOM emulation, from the keyboard alone, with a scripted plugin: completion of names
// from one `fields` question, operators, values through `suggest`, chips, marks and the free text.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import type { Transport } from '../../api/client';
import { PartsEnvProvider } from '../../api/useParts';
import { SettledCache } from '../../api/parts';
import type { FieldsAnswer, OpName, Requests, SuggestAnswer } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { addressStore } from '../../state/store';
import { FieldNamesProvider } from '../../state/fieldnames';
import { outcomeStore } from './outcome';
import { QueryBar } from './QueryBar';
import { SUGGEST_DEBOUNCE_MS } from './ConditionBuilder';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 6, 34, 56, 789);
const status = { complete: true, settled_before: 0 };

const calls: { op: OpName; request: Requests[OpName] }[] = [];
const transport: Transport = async (op, request) => {
  calls.push({ op, request });
  if (op === 'fields') {
    const a: FieldsAnswer = {
      fields: [
        { key: 'resource.attributes.service.name', kinds: ['str'], class: 'low', services: 3 },
        { key: 'attributes.http.route', kinds: ['str'], class: 'mid', services: 2 },
        { key: 'attributes.http.response.status_code', kinds: ['int'], class: 'low', services: 2 },
        { key: 'body.route', kinds: ['str'], class: 'high', services: 1 },
      ],
      services: 3,
      matched: 4,
      truncated: false,
      status,
    };
    return a as never;
  }
  if (op === 'suggest') {
    const term = (request as Requests['suggest']).term;
    const a: SuggestAnswer = { values: ['/pay', '/play', '/cart'].filter((v) => v.includes(term)), status };
    return a as never;
  }
  throw new Error(`unexpected ${op}`);
};

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

let root: Root | null = null;
let el: HTMLElement;

async function open(search: string) {
  window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}${search}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  const env = { transport, cache: new SettledCache() };
  await act(async () =>
    root!.render(
      <PartsEnvProvider env={env}>
        <FieldNamesProvider>
          <TooltipProvider>
            <QueryBar />
          </TooltipProvider>
        </FieldNamesProvider>
      </PartsEnvProvider>,
    ),
  );
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
  calls.length = 0;
  outcomeStore.clear();
});

const input = () => el.querySelector('[data-testid=builder-input]') as HTMLInputElement;
const options = () => [...el.querySelectorAll('[role=option]')].map((o) => o.textContent);
const active = () => el.querySelector('[role=option][data-active=true]')?.textContent;
const chips = () => [...el.querySelectorAll('[data-chip]')].map((c) => (c as HTMLElement).dataset.chip);
const w = () => new URLSearchParams(location.search).getAll('w');
const settle = (ms = 0) => act(async () => new Promise((r) => setTimeout(r, ms)));

async function type(target: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(target, value);
    target.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function key(target: HTMLElement, k: string) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
  });
}

describe('QueryBar', () => {
  it('builds a condition from the keyboard alone and writes it as a history step', async () => {
    await open('');
    expect(calls).toEqual([]);
    await act(async () => input().focus());
    await settle();
    expect(calls).toEqual([{ op: 'fields', request: { op: 'fields', after: expect.any(Number), before: expect.any(Number), limit: 20_000 } }]);

    await type(input(), 'rou');
    // Grouped by level, short names, services counted against the range's.
    expect(options()).toEqual(['Arecord attributehttp.routein 2 of 3 services', 'Bbodyroutein 1 of 3 services']);
    await key(input(), 'Enter');
    expect(options()).toEqual(['is one of', 'is not (or is missing)', 'contains', 'matches the regular expression']);
    await key(input(), 'Enter');

    await type(input(), '/');
    await type(input(), '/p');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    // Values are offered on entering the stage; then, debounced, one `suggest` for the last term only.
    expect(calls.filter((c) => c.op === 'suggest').map((c) => (c.request as Requests['suggest']).term)).toEqual(['', '/p']);
    expect(options()).toEqual(['“/p”', '/pay', '/play', 'no value']);
    await key(input(), 'ArrowDown');
    expect(active()).toBe('/pay');
    await key(input(), 'Enter');
    await type(input(), 'cart');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    // The typed text comes first, so that Enter takes exactly what was typed; a suggestion is one arrow away.
    expect([active(), options()]).toEqual(['“cart”', ['“cart”', '/cart', 'no value']]);
    await key(input(), 'ArrowDown');
    await key(input(), 'Enter');
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('/pay×/cart×');

    const steps = window.history.length;
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,attributes.http.route,/pay,/cart']);
    expect(window.history.length).toBe(steps + 1);
    expect(chips()).toEqual(['in,attributes.http.route,/pay,/cart']);
    // Names were read once for the range, whatever was typed.
    expect(calls.filter((c) => c.op === 'fields')).toHaveLength(1);
  });

  it('edits the last chip with Backspace, cancels with Escape, and removes', async () => {
    await open('&w=in,level,error&w=gte,attributes.http.response.status_code,500');
    await act(async () => input().focus());
    await key(input(), 'Backspace');
    expect(chips()).toEqual(['in,level,error']);
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('status_codeis at least');
    expect(input().value).toBe('500');
    await type(input(), '400');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,level,error', 'gte,attributes.http.response.status_code,400']);

    await key(input(), 'Backspace');
    await key(input(), 'Escape');
    expect(chips()).toEqual(['in,level,error', 'gte,attributes.http.response.status_code,400']);
    expect(el.querySelector('[data-testid=draft]')).toBeNull();

    // Backspace in an emptied value input goes back to the operators that fit the field's kinds.
    await key(input(), 'Backspace');
    expect(input().value).toBe('400');
    await type(input(), '');
    await key(input(), 'Backspace');
    expect(options()).toEqual(['is one of', 'is not (or is missing)', 'is greater than', 'is at least', 'is less than', 'is at most']);
    await key(input(), 'Escape');

    await act(async () => (el.querySelector('button[aria-label="Remove the condition on level"]') as HTMLElement).click());
    expect(w()).toEqual(['gte,attributes.http.response.status_code,400']);
  });

  it('offers the fixed levels and "no value", with no suggest call', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'level');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    expect(options()).toEqual(['“level”', 'trace', 'debug', 'info', 'warn', 'error', 'fatal', 'unknown', 'no value'].slice(1));
    await key(input(), 'ArrowUp');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,level,!0']);
    expect(chips()).toEqual(['in,level,!0']);
    expect(el.querySelector('[data-chip]')?.textContent).toContain('is missing');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    expect(calls.filter((c) => c.op === 'suggest')).toEqual([]);
  });

  it('marks searched conditions and shows a refusal on its chip', async () => {
    await open('&w=in,resource.attributes.service.name,checkout&w=regex,attributes.user.id,(&q=timeout');
    const q = addressStore().get();
    const query = { after: q.window.after, before: q.window.before, where: q.address.w, text: { value: 'timeout', match: 'contains', scope: 'body' } as const };
    await act(async () => {
      outcomeStore.publish('chart', { query, searched: ['text', 'attributes.user.id'], refusal: null });
      outcomeStore.publish('list', { query, searched: [], refusal: { message: 'the regular expression does not compile', at: '/query/where/1/value' } });
    });
    const states = [...el.querySelectorAll('[data-chip]')].map((c) => (c as HTMLElement).dataset.state);
    expect(states).toEqual(['ok', 'error']);
    expect(el.querySelector('[data-state=error]')?.textContent).toContain('the regular expression does not compile');
    expect(el.querySelector('[data-testid=text-box]')?.textContent).toContain('searched');

    // The refused condition fixed: the marks of the old answer go.
    await act(async () => addressStore().set('query', { w: [q.address.w[0]!, { key: 'attributes.user.id', op: 'regex', value: '\\(' }] }));
    expect([...el.querySelectorAll('[data-chip]')].map((c) => (c as HTMLElement).dataset.state)).toEqual(['ok', 'ok']);
  });

  it('marks a searched chip', async () => {
    await open('&w=regex,attributes.user.id,u.*');
    const s = addressStore().get();
    await act(async () => outcomeStore.publish('list', { query: { ...s.window, where: s.address.w }, searched: ['attributes.user.id'], refusal: null }));
    expect((el.querySelector('[data-chip]') as HTMLElement).dataset.state).toBe('searched');
  });

  it('writes the free text and its switches, and says what is searched', async () => {
    await open('');
    const text = el.querySelector('[data-testid=query-text]') as HTMLInputElement;
    await type(text, 'timeout');
    expect(el.querySelector('[data-testid=text-says]')?.textContent).toContain('“timeout” inside the body');
    expect(new URLSearchParams(location.search).get('q')).toBeNull();
    await key(text, 'Enter');
    expect(new URLSearchParams(location.search).get('q')).toBe('timeout');
    const steps = window.history.length;
    await act(async () => (el.querySelector('[aria-label="Search in"] button:last-child') as HTMLElement).click());
    await act(async () => (el.querySelector('[aria-label="Match"] button:last-child') as HTMLElement).click());
    const sp = new URLSearchParams(location.search);
    expect([sp.get('qs'), sp.get('qm')]).toEqual(['all', 'equals']);
    expect(window.history.length).toBe(steps + 2);
    expect(el.querySelector('[data-testid=text-says]')?.textContent).toContain('a value of any field that is exactly “timeout”');
    // The bar asked nothing by itself.
    expect(calls).toEqual([]);
  });
});
