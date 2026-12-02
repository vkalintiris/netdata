import { describe, expect, it } from 'vitest';
import { clashes, registerShortcut, registeredShortcuts, showListView } from './keys';

describe('the registry of keys', () => {
  it('lists what features register while they are registered, and finds clashes', () => {
    const p = { keys: ['p'], label: 'Pause', scope: 'page' as const };
    const off = registerShortcut(p);
    const list = { keys: ['p'], label: 'Pin', scope: 'list' as const };
    const off2 = registerShortcut(list);
    expect(registeredShortcuts()).toEqual([p, list]);
    expect(clashes(registeredShortcuts())).toEqual([{ key: 'p', a: p, b: list }]);
    off();
    off2();
    expect(registeredShortcuts()).toEqual([]);
  });
});

describe('a shortcut registered by several pieces', () => {
  it('is listed once, until the last piece removes it; a removal called twice counts once', () => {
    const menu = { keys: ['Enter'], label: 'Choose', scope: 'menu' as const };
    const a = registerShortcut(menu);
    const b = registerShortcut(menu);
    expect(registeredShortcuts()).toEqual([menu]);
    a();
    a();
    expect(registeredShortcuts()).toEqual([menu]);
    b();
    expect(registeredShortcuts()).toEqual([]);
  });
});

describe('the scope of a view over the list', () => {
  it("hides the list's keys while a view is shown, and lists the view's own", () => {
    const listDown = { keys: ['ArrowDown'], label: 'Next row', scope: 'list' as const };
    const aroundDown = { keys: ['ArrowDown'], label: 'Next line', scope: 'around' as const };
    const page = { keys: ['?'], label: 'Help', scope: 'page' as const };
    const offs = [registerShortcut(listDown), registerShortcut(page)];
    const shown = showListView();
    const offView = registerShortcut(aroundDown);
    expect(registeredShortcuts()).toEqual([page, aroundDown]);
    expect(clashes(registeredShortcuts())).toEqual([]);
    offView();
    shown();
    shown();
    expect(registeredShortcuts()).toEqual([listDown, page]);
    for (const off of offs) off();
  });
});
