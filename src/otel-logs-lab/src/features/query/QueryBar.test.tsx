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
import { openConditionBuilder } from '../../state/actions';
import { outcomeStore } from '../../state/outcome';
import { StatsProvider } from '../../state/stats';
import { QueryBar } from './QueryBar';
import { SUGGEST_DEBOUNCE_MS } from './ConditionBuilder';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 6, 34, 56, 789);
const status = { complete: true, settled_before: 0 };

const calls: { op: OpName; request: Requests[OpName] }[] = [];
/** The shared answer cut at its limit: names beyond it are found only by a search with a term. */
let namesCut = false;
const transport: Transport = async (op, request) => {
  calls.push({ op, request });
  if (op === 'fields' && namesCut) {
    const term = (request as Requests['fields']).term;
    const all = [
      { key: 'attributes.http.route', kinds: ['str'], class: 'mid', services: 2 },
      { key: 'body.commit.record.content.items[].text', kinds: ['str'], class: 'high', services: 1 },
    ] satisfies FieldsAnswer['fields'];
    const fields = term === undefined ? all.slice(0, 1) : all.filter((f) => f.key.includes(term));
    return { fields, services: 3, matched: term === undefined ? 30_000 : fields.length, truncated: term === undefined, status } as never;
  }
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
    const r = request as Requests['suggest'];
    const term = r.term;
    // `slow`: the first part covers the newest hour and leaves a continuation that never answers, so the
    // walk is still searching; `many`: more values match than the list holds.
    if (term === 'slow') {
      if (r.next) return new Promise(() => {}) as never;
      const a: SuggestAnswer = {
        values: ['slow-1'],
        truncated: false,
        status: { complete: false, covered: { after: r.before - 3600, before: r.before }, next: { v: 1 }, settled_before: 0, issues: [{ kind: 'remote_unavailable', files: 2 }] },
      };
      return a as never;
    }
    if (term === 'many') return { values: ['many-1', 'many-2'], truncated: true, status } as never;
    const a: SuggestAnswer = { values: ['/pay', '/play', '/cart'].filter((v) => v.includes(term)), truncated: false, status };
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
        <StatsProvider>
          <FieldNamesProvider>
            <TooltipProvider>
              <QueryBar />
              {/* The list's region, where Escape in a box sends the focus once nothing is left to close. */}
              <div data-region="list" tabIndex={-1}>
                <div role="listbox" tabIndex={0} aria-label="Log records" data-testid="list-rows" />
              </div>
            </TooltipProvider>
          </FieldNamesProvider>
        </StatsProvider>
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
const options = () => [...document.querySelectorAll('[role=option]')].map((o) => o.textContent);
const active = () => document.querySelector('[role=option][data-active=true]')?.textContent;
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
  it('completes a name the shared answer does not hold by asking the plugin, once typing pauses', async () => {
    namesCut = true;
    try {
      await open('');
      await act(async () => input().focus());
      await settle();
      expect(document.body.textContent).toContain('Not every name is listed: type part of a name to search them all.');
      await type(input(), 'ite');
      await type(input(), 'items');
      await settle(SUGGEST_DEBOUNCE_MS + 20);
      const terms = calls.filter((c) => c.op === 'fields').map((c) => (c.request as Requests['fields']).term);
      expect(terms).toEqual([undefined, 'items']);
      expect(options()).toEqual(['Bcommit.record.content.items[].textin 1 of 3 services']);
    } finally {
      namesCut = false;
    }
  });

  it('builds a condition from the keyboard alone and writes it as a history step', async () => {
    await open('');
    expect(calls).toEqual([]);
    await act(async () => input().focus());
    await settle();
    expect(calls).toEqual([{ op: 'fields', request: { op: 'fields', after: expect.any(Number), before: expect.any(Number), limit: 20_000 } }]);

    await type(input(), 'rou');
    // Grouped by level, short names, services counted against the range's.
    expect(options()).toEqual(['Ahttp.routein 2 of 3 services', 'Broutein 1 of 3 services']);
    // Each level is a group named by its heading; the marks are silent.
    expect([...document.querySelectorAll('[role=listbox] [role=group]')].map((g) => document.getElementById(g.getAttribute('aria-labelledby')!)?.textContent)).toEqual(['Record attributes', 'Body']);
    await key(input(), 'Enter');
    expect(options()).toEqual(['is one of', 'is not (or is missing)', 'contains', 'matches the regular expression', 'is greater than', 'is at least', 'is less than', 'is at most']);
    // Inside a condition being built the first operator is highlighted, and Enter takes it.
    expect(active()).toBe('is one of');
    await key(input(), 'Enter');

    await type(input(), '/');
    await type(input(), '/p');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    // Values are offered on entering the stage; then, debounced, one `suggest` for the last term only.
    expect(calls.filter((c) => c.op === 'suggest').map((c) => (c.request as Requests['suggest']).term)).toEqual(['', '/p']);
    expect(options()).toEqual(['“/p”', '/pay', '/play', 'no value']);
    // Once something is typed the first value (the typed text) is highlighted.
    expect(active()).toBe('“/p”');
    await key(input(), 'ArrowDown');
    expect(active()).toBe('/pay');
    await key(input(), 'Enter');
    await type(input(), 'cart');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    expect([active(), options()]).toEqual(['“cart”', ['“cart”', '/cart', 'no value']]);
    await key(input(), 'ArrowDown');
    await key(input(), 'Enter');
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('/pay×/cart××');

    const steps = window.history.length;
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,attributes.http.route,/pay,/cart']);
    expect(window.history.length).toBe(steps + 1);
    expect(chips()).toEqual(['in,attributes.http.route,/pay,/cart']);
    // Names were read once for the range, whatever was typed.
    expect(calls.filter((c) => c.op === 'fields')).toHaveLength(1);
  });

  it('starts nothing on a second Enter after a condition was added', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'rou');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    await type(input(), '/pay');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,attributes.http.route,/pay']);
    await key(input(), 'Enter');
    expect(el.querySelector('[data-testid=draft]')).toBeNull();
    expect(active()).toBeUndefined();
  });

  it('stops at 64 conditions, the most the agent takes, and says so', async () => {
    const many = Array.from({ length: 64 }, (_, i) => `&w=in,attributes.k${i},a`).join('');
    await open(many);
    await act(async () => input().focus());
    await type(input(), 'rou');
    expect(document.querySelector('[data-testid=builder-note]')?.textContent).toContain('The query holds 64 conditions, the most the agent takes: remove one to add another.');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    await type(input(), '/pay');
    await key(input(), 'Enter');
    expect(w()).toHaveLength(64);
    expect(el.querySelector('[role=alert]')?.textContent).toBe('The query holds 64 conditions, the most the agent takes: remove one to add another.');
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
    // The first Escape closes the list and keeps the draft; the second drops it.
    await key(input(), 'Escape');
    expect(document.querySelector('[data-testid=builder-popup]')).toBeNull();
    expect(el.querySelector('[data-testid=draft]')).not.toBeNull();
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
    await key(input(), 'Escape');

    const remove = el.querySelector('button[aria-label="Remove the condition on level"]') as HTMLElement;
    await act(async () => remove.focus());
    await act(async () => remove.click());
    expect(w()).toEqual(['gte,attributes.http.response.status_code,400']);
    // The × goes with its chip: the focus goes to the condition box, not to the document.
    expect(document.activeElement).toBe(input());
  });

  it('drops a half-built condition with its ×, and Enter takes a typed value equal to a suggestion', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'level');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    await act(async () => (el.querySelector('[data-testid=draft-drop]') as HTMLElement).click());
    expect([el.querySelector('[data-testid=draft]'), w(), document.activeElement === input()]).toEqual([null, [], true]);
    await type(input(), 'level');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    await type(input(), 'error');
    expect(active()).toBe('error');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,level,error']);
  });

  it('offers the fixed levels and "no value", with no suggest call', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'level');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    expect(options()).toEqual(['trace', 'debug', 'info', 'warn', 'error', 'fatal', 'unknown', 'no value']);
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
      outcomeStore.publish('list', { query, searched: [], refusal: { code: 'invalid_regex', message: 'the regular expression does not compile', at: '/query/where/1/value' } });
    });
    const states = [...el.querySelectorAll('[data-chip]')].map((c) => (c as HTMLElement).dataset.state);
    expect(states).toEqual(['ok', 'error']);
    // Plain words by the refusal's code; the plugin's own message is behind the info mark.
    const refused = el.querySelector('[data-state=error]')!;
    expect(refused.querySelector('[data-testid=chip-refusal]')?.textContent).toBe('Not a valid regular expression.i');
    expect(refused.textContent).not.toContain('the regular expression does not compile');
    expect(refused.querySelector('button[aria-label="What the agent said"]')).not.toBeNull();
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
    const says = () => el.querySelector('[data-testid=text-says]')?.textContent;
    const pressed = (group: string) => el.querySelector(`[aria-label="${group}"] [aria-pressed=true]`)?.textContent;
    const steps = window.history.length;
    // With no text the switches change no question: no history step, nothing in the address yet.
    await act(async () => (el.querySelector('[aria-label="Search in"] button:last-child') as HTMLElement).click());
    await act(async () => (el.querySelector('[aria-label="Match"] button:last-child') as HTMLElement).click());
    expect([pressed('Search in'), pressed('Match'), window.history.length, location.search.includes('qs=')]).toEqual(['All fields', 'Whole value', steps, false]);
    await type(text, 'timeout');
    expect(says()).toBe('Searches every field for a value that is exactly “timeout”: fast.');
    expect(new URLSearchParams(location.search).get('q')).toBeNull();
    await key(text, 'Enter');
    let sp = new URLSearchParams(location.search);
    expect([sp.get('q'), sp.get('qs'), sp.get('qm'), window.history.length]).toEqual(['timeout', 'all', 'equals', steps + 1]);
    // With text, a switch changes the question: a history step.
    await act(async () => (el.querySelector('[aria-label="Match"] button:first-child') as HTMLElement).click());
    sp = new URLSearchParams(location.search);
    expect([sp.get('qm'), window.history.length]).toEqual([null, steps + 2]);
    expect(says()).toBe('Searches every field for “timeout”, ignoring case: slower over long ranges.');
    // The bar asked nothing by itself.
    expect(calls).toEqual([]);
  });

  it('keeps fast typing after the operator and takes the typed text on Enter', async () => {
    await open('');
    await act(async () => input().focus());
    await settle();
    // Every key in one batch: no render between them, as with a tool that types faster than React renders.
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      const typeNow = (v: string) => {
        set.call(input(), v);
        input().dispatchEvent(new Event('input', { bubbles: true }));
      };
      const keyNow = (k: string) => input().dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
      typeNow('service.name');
      keyNow('Enter');
      // The first operator is highlighted: Enter takes it.
      keyNow('Enter');
      for (let i = 1; i <= 'gateway'.length; i++) typeNow('gateway'.slice(0, i));
      keyNow('Enter');
    });
    expect(w()).toEqual(['in,resource.attributes.service.name,gateway']);
  });

  it('focuses the input when an operator is chosen by click, and keeps what is typed', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'route');
    await key(input(), 'Enter');
    await act(async () => input().blur());
    await act(async () => input().focus());
    const op = [...document.querySelectorAll('[role=option]')].find((o) => o.textContent === 'is one of') as HTMLElement;
    await act(async () => op.click());
    expect(document.activeElement).toBe(input());
    await type(input(), 'gateway');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,attributes.http.route,gateway']);
  });

  it('opens the builder for a field when another part of the page asks', async () => {
    await open('');
    await act(async () => openConditionBuilder('attributes.http.route'));
    expect(document.activeElement).toBe(input());
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('http.route');
    expect(options()).toEqual(['is one of', 'is not (or is missing)', 'contains', 'matches the regular expression', 'is greater than', 'is at least', 'is less than', 'is at most']);
  });

  it('says while older files are searched, when more values match, and what was not searched', async () => {
    await open('&zone=utc');
    await act(async () => input().focus());
    await type(input(), 'rou');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    const note = () => document.querySelector('[data-testid=builder-note]')?.textContent ?? '';
    await type(input(), 'slow');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    expect(note()).toContain('Still searching older files (complete from 2026-11-30 05:34:57 UTC).');
    expect(note()).toContain('Some values may be missing: 2 files in remote storage were not searched.');
    await type(input(), 'many');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    expect(note()).toContain('More values match: type more.');
    expect(note()).not.toContain('Still searching');
  });

  it('opens the existing condition of a family for editing instead of replacing it, by keyboard and by mouse', async () => {
    await open('&w=in,attributes.http.route,/pay,/cart');
    await act(async () => input().focus());
    await type(input(), 'http.route');
    await key(input(), 'Enter');
    // "is not" by keyboard: the condition of the family opens under it, its values kept, and the line says so.
    await key(input(), 'ArrowDown');
    await key(input(), 'Enter');
    expect(chips()).toEqual([]);
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('http.routeis not (or is missing)/pay×/cart××');
    expect(document.querySelector('[data-testid=builder-notice]')?.textContent).toBe('http.route already has a condition of this kind: editing it.');
    expect(w()).toEqual(['in,attributes.http.route,/pay,/cart']);
    await key(input(), 'Enter');
    expect(w()).toEqual(['not_in,attributes.http.route,/pay,/cart']);
    expect(document.querySelector('[data-testid=builder-notice]')).toBeNull();

    // "is one of" by mouse.
    await type(input(), 'http.route');
    await key(input(), 'Enter');
    const op = [...document.querySelectorAll('[role=option]')].find((o) => o.textContent === 'is one of') as HTMLElement;
    await act(async () => op.click());
    expect(el.querySelector('[data-testid=draft]')?.textContent).toContain('http.routeis one of/pay×/cart××');
    expect(document.querySelector('[data-testid=builder-notice]')).not.toBeNull();
    await key(input(), 'Escape');
    await key(input(), 'Escape');
    expect([w(), chips()]).toEqual([['not_in,attributes.http.route,/pay,/cart'], ['not_in,attributes.http.route,/pay,/cart']]);
  });

  it('leaves either box for the list on Escape once nothing is left to close or undo', async () => {
    await open('&w=in,level,error');
    const list = el.querySelector('[data-testid=list-rows]');
    await act(async () => input().focus());
    await type(input(), 'http');
    expect(document.querySelector('[data-testid=builder-popup]')).not.toBeNull();
    await key(input(), 'Escape');
    expect(document.querySelector('[data-testid=builder-popup]')).toBeNull();
    expect(document.activeElement).toBe(input());
    await key(input(), 'Escape');
    expect(input().value).toBe('');
    expect(document.activeElement).toBe(input());
    await key(input(), 'Escape');
    expect(document.activeElement).toBe(list);
    expect(w()).toEqual(['in,level,error']);

    const text = el.querySelector('[data-testid=query-text]') as HTMLInputElement;
    await act(async () => text.focus());
    await type(text, 'timeout');
    await key(text, 'Escape');
    expect(text.value).toBe('');
    expect(document.activeElement).toBe(text);
    await key(text, 'Escape');
    expect(document.activeElement).toBe(list);
  });

  it('draws the completion list above the page, outside the chips box', async () => {
    await open('');
    await act(async () => input().focus());
    const popup = document.querySelector('[data-testid=builder-popup]');
    expect(popup?.parentElement).toBe(document.body);
    expect(el.contains(popup)).toBe(false);
  });

  it('asks nothing for an id field and takes a pasted value', async () => {
    await open('');
    await act(async () => input().focus());
    await type(input(), 'trace_id');
    await key(input(), 'Enter');
    await key(input(), 'Enter');
    await settle(SUGGEST_DEBOUNCE_MS + 20);
    expect(document.querySelector('[data-testid=builder-note]')?.textContent).toContain('Values of this field are not offered: paste or type the whole value.');
    await type(input(), '4bf92f3577b34da6a3ce929d0e0e4736');
    await key(input(), 'Enter');
    expect(w()).toEqual(['in,trace_id,4bf92f3577b34da6a3ce929d0e0e4736']);
    expect(calls.filter((c) => c.op === 'suggest')).toEqual([]);
  });
});
