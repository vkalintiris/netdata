// @vitest-environment jsdom
// Small shared pieces: a refused chip in plain words with the server's message behind the info mark;
// `FieldMark` silent for screen readers; `Truncate` inside a control (no Tab stop, no name of its own); the
// keys of menus, dialogs and popovers, registered once however many are mounted.

import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it } from 'vitest';
import { Chip } from './Chip';
import { FieldMark } from './FieldMark';
import { refusalWords } from './refusal';
import { Truncate, cutFront, textWidth } from './Truncate';
import { Dialog } from './ui/Dialog';
import { Menu } from './ui/Menu';
import { Popover } from './ui/Popover';
import { TooltipProvider } from './ui/Tooltip';
import { registeredShortcuts } from '../state/keys';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | null = null;
let el: HTMLElement;

async function render(node: ReactNode) {
  el = document.createElement('div');
  document.body.append(el);
  root = createRoot(el);
  await act(async () => root!.render(<TooltipProvider>{node}</TooltipProvider>));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  el.remove();
});

const RE = { key: 'attributes.user.id', op: 'regex' as const, value: '(' };

describe('a refused chip', () => {
  it('says what is wrong in plain words, the message behind the info mark', async () => {
    await render(<Chip condition={RE} error={{ code: 'invalid_regex', message: 'the regular expression on `attributes.user.id` does not compile: x', at: '/query/where/0' }} />);
    const refusal = el.querySelector('[data-testid=chip-refusal]')!;
    expect(refusal.textContent).toBe('Not a valid regular expression.i');
    expect(el.textContent).not.toContain('does not compile');
    const mark = refusal.querySelector('button[aria-label="What the agent said"]') as HTMLButtonElement;
    await act(async () => mark.click());
    expect(document.body.textContent).toContain('the regular expression on `attributes.user.id` does not compile: x');
  });

  it('a code it does not know reads neutrally, with the message behind the mark', async () => {
    await render(<Chip condition={RE} error={{ code: 'something_new', message: 'raw words', at: '' }} />);
    expect(el.querySelector('[data-testid=chip-refusal]')!.textContent).toBe('The agent refused this condition.i');
  });

  it('has words for the codes of conditions the plugin refuses', () => {
    const codes = ['invalid_regex', 'invalid_number', 'unknown_level', 'unknown_key', 'operator_not_allowed', 'repeated_condition', 'no_values', 'invalid_id', 'out_of_range', 'condition_not_allowed', 'invalid_request'];
    const words = codes.map(refusalWords);
    expect(words).not.toContain(refusalWords('nope'));
    expect(new Set(words).size).toBe(codes.length);
  });
});

describe('FieldMark', () => {
  it('says the level to screen readers, or nothing when silent', async () => {
    await render(
      <>
        <FieldMark path="attributes.a" />
        <FieldMark path="attributes.a" silent />
      </>,
    );
    const [said, silent] = [...el.querySelectorAll('[title]')] as HTMLElement[];
    expect(said!.querySelector('.sr-only')?.textContent).toBe('record attribute');
    expect(said!.getAttribute('aria-hidden')).toBeNull();
    expect(silent!.getAttribute('aria-hidden')).toBe('true');
    expect(silent!.querySelector('.sr-only')).toBeNull();
  });
});

describe('Truncate', () => {
  const cutWidths = () => {
    Object.defineProperty(HTMLElement.prototype, 'scrollWidth', { configurable: true, get: () => 300 });
    Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 100 });
  };
  const restore = () => {
    delete (HTMLElement.prototype as { scrollWidth?: number }).scrollWidth;
    delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth;
  };

  it('a cut label alone is a Tab stop with the whole text as its name', async () => {
    cutWidths();
    try {
      await render(<Truncate text="a long label" />);
      const span = el.querySelector('[data-cut]') as HTMLElement;
      expect([span.tabIndex, span.getAttribute('aria-label')]).toEqual([0, 'a long label']);
    } finally {
      restore();
    }
  });

  it('a cut label inside a control adds no Tab stop and no name', async () => {
    cutWidths();
    try {
      await render(
        <button type="button">
          <Truncate text="a long label" inControl />
        </button>,
      );
      const span = el.querySelector('[data-cut]') as HTMLElement;
      expect(span.hasAttribute('tabindex')).toBe(false);
      expect(span.hasAttribute('aria-label')).toBe(false);
      expect(el.querySelector('button')!.textContent).toBe('a long label');
    } finally {
      restore();
    }
  });

  describe('cut at the front', () => {
    // One pixel per character.
    const fits = (room: number) => (s: string) => s.length <= room;
    const name = 'body.commit.record.embed.external.content.items[].text';

    it('keeps the longest tail of whole segments that fits', () => {
      expect(cutFront(name, fits(100))).toBe(name);
      expect(cutFront(name, fits(30))).toBe('…external.content.items[].text');
      expect(cutFront(name, fits(22))).toBe('…content.items[].text');
      expect(cutFront(name, fits(13))).toBe('…items[].text');
      expect(cutFront(name, fits(12))).toBe('…text');
      expect(cutFront(name, fits(6))).toBe('…text');
    });

    it('cuts the last segment itself only when it does not fit', () => {
      expect(cutFront(name, fits(4))).toBe('…ext');
      expect(cutFront('averyveryverylongname', fits(8))).toBe('…ongname');
      expect(cutFront('x', fits(0))).toBe('…x');
      expect(cutFront('a/b/c', fits(3))).toBe('…c');
    });

    it('shows the tail in its box, the whole name for screen readers; whole while nothing is laid out', async () => {
      const measure = textWidth.measure;
      textWidth.measure = (_el, t) => t.length * 10;
      Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 130 });
      try {
        await render(
          <button type="button">
            <Truncate text="a.b.content.items[].text" from="start" inControl />
          </button>,
        );
        const span = el.querySelector('[data-truncate]') as HTMLElement;
        expect(span.dataset.cut).toBe('true');
        expect(span.querySelector('[aria-hidden]')!.textContent).toBe('…items[].text');
        expect(span.querySelector('.sr-only')!.textContent).toBe('a.b.content.items[].text');
        // The box keeps the whole name's width, so the room it measures is not the cut text's.
        expect(span.style.width).toBe('240px');
      } finally {
        textWidth.measure = measure;
        delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth;
      }
      await render(<Truncate text="a.b.content.items[].text" from="start" />);
      const span = el.querySelector('[data-truncate]') as HTMLElement;
      expect([span.textContent, span.hasAttribute('data-cut')]).toEqual(['a.b.content.items[].text', false]);
    });
  });

  it('a label that fits has nothing extra', async () => {
    await render(<Truncate text="short" />);
    const span = el.querySelector('span') as HTMLElement;
    expect([span.hasAttribute('data-cut'), span.hasAttribute('tabindex'), span.hasAttribute('aria-label')]).toEqual([false, false, false]);
  });
});

describe('the keys of menus, dialogs and popovers', () => {
  it('are registered by the pieces themselves, each entry once however many are mounted', async () => {
    const labels = () => registeredShortcuts().map((s) => `${s.scope}: ${s.label}`);
    await render(
      <>
        <Menu />
        <Menu />
        <Dialog />
        <Dialog />
        <Popover />
      </>,
    );
    expect(labels()).toEqual(['menu: Choose in a menu; a letter jumps to an item', 'menu: Close the menu', 'dialog: Close the panel or dialog']);
    await act(async () => root!.render(<TooltipProvider><Popover /></TooltipProvider>));
    expect(labels()).toEqual(['dialog: Close the panel or dialog']);
    await act(async () => root!.render(<TooltipProvider>{null}</TooltipProvider>));
    expect(labels()).toEqual([]);
  });
});
