import { describe, expect, it } from 'vitest';
import { clashes, registerShortcut, registeredShortcuts } from './keys';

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
