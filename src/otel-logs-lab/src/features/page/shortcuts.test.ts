// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { clashes } from '../../state/keys';
import { FEATURE_SHORTCUTS, isTypingTarget, PAGE_SHORTCUTS, pageShortcutOf, uncovered, type KeyPress } from './shortcuts';

function press(key: string, target: EventTarget | null = document.body, extra: Partial<KeyPress> = {}): KeyPress {
  return { key, ctrlKey: false, metaKey: false, altKey: false, defaultPrevented: false, target, ...extra };
}

describe('the page keys and the collected keys', () => {
  it('use no key twice where both would act', () => {
    expect(clashes([...PAGE_SHORTCUTS, ...FEATURE_SHORTCUTS])).toEqual([]);
  });

  it('a collected entry gives way to a registered one of the same scope and key', () => {
    const registered = [{ keys: ['↑', '↓'], label: 'Move', scope: 'list' as const }];
    const left = uncovered(registered);
    expect(left.some((s) => s.scope === 'list' && s.keys.includes('↑'))).toBe(false);
    expect(left.some((s) => s.scope === 'list' && s.keys.includes('Enter'))).toBe(true);
    expect(left.some((s) => s.scope === 'record' && s.keys.includes('↑'))).toBe(true);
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
