import { describe, expect, it } from 'vitest';
import { fieldsFreeze, liveFreeze } from './live';

describe('the frozen time of live mode', () => {
  it('notifies on a change only, and keeps the fields panel\'s names', () => {
    let n = 0;
    const off = liveFreeze.subscribe(() => n++);
    liveFreeze.set(1000);
    liveFreeze.set(1000);
    expect(liveFreeze.get()).toBe(1000);
    expect(fieldsFreeze.get()).toBe(1000);
    liveFreeze.set(null);
    expect(n).toBe(2);
    off();
  });
});
