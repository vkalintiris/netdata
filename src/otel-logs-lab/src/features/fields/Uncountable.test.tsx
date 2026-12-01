// @vitest-environment jsdom
// The value search of a field that cannot be counted, with a scripted plugin: cut values are shown as the
// start of longer values (copy only), and the note says when more values match and what was not searched.

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it } from 'vitest';
import type { Transport } from '../../api/client';
import { SettledCache } from '../../api/parts';
import { PartsEnvProvider } from '../../api/useParts';
import type { SuggestAnswer } from '../../api/wire';
import { TooltipProvider } from '../../components/ui/Tooltip';
import { SUGGEST_DEBOUNCE_MS, ValueSearch } from './Uncountable';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.UTC(2026, 10, 30, 6, 34, 56, 789);

const transport: Transport = async (op) => {
  if (op !== 'suggest') throw new Error(`unexpected ${op}`);
  const a: SuggestAnswer = {
    values: ['https://a/long', 'https://b'],
    cut: [0],
    truncated: true,
    status: { complete: true, settled_before: 0, issues: [{ kind: 'source_failed', files: 3 }] },
  };
  return a as never;
};

let root: Root | null = null;
let el: HTMLElement;

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
});

describe('ValueSearch', () => {
  it('shows cut values as the start of longer values and says what the list leaves out', async () => {
    window.history.replaceState(null, '', `/?v=1&fakenow=${NOW}`);
    window.dispatchEvent(new PopStateEvent('popstate'));
    el = document.createElement('div');
    document.body.append(el);
    root = createRoot(el);
    await act(async () =>
      root!.render(
        <TooltipProvider>
          <PartsEnvProvider env={{ transport, cache: new SettledCache() }}>
            <ValueSearch fieldKey="attributes.url.full" />
          </PartsEnvProvider>
        </TooltipProvider>,
      ),
    );
    const input = el.querySelector('input') as HTMLInputElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'https');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => new Promise((r) => setTimeout(r, SUGGEST_DEBOUNCE_MS + 30)));
    expect([...el.querySelectorAll('li')].map((li) => li.textContent)).toEqual(['https://a/long…start of longer values', 'https://b']);
    expect([...el.querySelectorAll('[data-testid=suggest-state] p')].map((p) => p.textContent)).toEqual([
      'more values match: type more',
      'Some values may be missing: 3 files could not be read.',
    ]);
  });
});
