// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { clashes, FEATURE_SHORTCUTS, isTypingTarget, PAGE_SHORTCUTS, pageShortcutOf, registered, registerShortcut, type KeyPress } from './shortcuts';

function press(key: string, target: EventTarget | null = document.body, extra: Partial<KeyPress> = {}): KeyPress {
  return { key, ctrlKey: false, metaKey: false, altKey: false, defaultPrevented: false, target, ...extra };
}

describe('the shortcut registry', () => {
  it('has no key used twice where both would act', () => {
    expect(clashes([...PAGE_SHORTCUTS, ...FEATURE_SHORTCUTS])).toEqual([]);
  });

  it('finds a clash in one scope, and between a page key and any region', () => {
    const a = { keys: ['x'], label: 'a', scope: 'list' as const };
    const b = { keys: ['x', 'y'], label: 'b', scope: 'list' as const };
    const c = { keys: ['x'], label: 'c', scope: 'record' as const };
    const p = { keys: ['y'], label: 'p', scope: 'page' as const };
    expect(clashes([a, b, c, p]).map((x) => [x.key, x.a.label, x.b.label])).toEqual([
      ['x', 'a', 'b'],
      ['y', 'b', 'p'],
    ]);
  });

  it('lists what a feature registers, until it unregisters', () => {
    const s = { keys: ['Space'], label: 'Pause', scope: 'list' as const };
    const off = registerShortcut(s);
    expect(registered()).toContain(s);
    off();
    expect(registered()).not.toContain(s);
  });
});

describe('a key press', () => {
  it('works a page shortcut outside text inputs', () => {
    expect(pageShortcutOf(press('?'))?.action).toBe('help');
    expect(pageShortcutOf(press('/'))?.action).toBe('text');
    expect(pageShortcutOf(press('l'))?.action).toBe('region:list');
    expect(pageShortcutOf(press('x'))).toBeNull();
  });

  it('is left alone with a modifier, or when a region already used it', () => {
    expect(pageShortcutOf(press('l', document.body, { ctrlKey: true }))).toBeNull();
    expect(pageShortcutOf(press('l', document.body, { metaKey: true }))).toBeNull();
    expect(pageShortcutOf(press('l', document.body, { altKey: true }))).toBeNull();
    expect(pageShortcutOf(press('l', document.body, { defaultPrevented: true }))).toBeNull();
  });

  it('is never taken while the user types, or in a menu whose letters jump', () => {
    document.body.innerHTML = `
      <input id="text"><input id="box" type="checkbox"><textarea id="area"></textarea><select id="sel"></select>
      <div contenteditable="true"><span id="editable">x</span></div>
      <div role="menu"><div id="item" role="menuitem">x</div></div>
      <button id="btn">b</button><div role="listbox" id="list" tabindex="0"></div>`;
    const el = (id: string) => document.getElementById(id);
    for (const id of ['text', 'area', 'sel', 'editable', 'item']) {
      expect(isTypingTarget(el(id))).toBe(true);
      expect(pageShortcutOf(press('/', el(id)))).toBeNull();
    }
    for (const id of ['box', 'btn', 'list']) expect(pageShortcutOf(press('/', el(id)))?.action).toBe('text');
  });
});
