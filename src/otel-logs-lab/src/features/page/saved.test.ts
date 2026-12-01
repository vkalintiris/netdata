import { describe, expect, it } from 'vitest';
import { decodeAddress, defaults, encodeAddress, type Address } from '../../state/address';
import { addressToOpen, SAVED_KEY, SavedSearches, searchToSave, suggestName, type KeyValue } from './saved';

class Memory implements KeyValue {
  data = new Map<string, string>();
  failWrites = false;
  getItem(k: string) {
    return this.data.get(k) ?? null;
  }
  setItem(k: string, v: string) {
    if (this.failWrites) throw new DOMException('quota', 'QuotaExceededError');
    this.data.set(k, v);
  }
}

const make = (kv: KeyValue | null | (() => KeyValue | null)) => new SavedSearches(typeof kv === 'function' ? kv : () => kv, () => 1000);

describe('saved searches in the browser', () => {
  it('saves, lists by name, renames and deletes, under a versioned key', () => {
    const kv = new Memory();
    const s = make(kv);
    const b = s.save(' errors  of checkout ', '?v=1&q=b', false)!;
    s.save('Alpha', '?v=1&q=a', true);
    expect(s.get()).toEqual({
      items: [
        { id: expect.any(String), name: 'Alpha', search: '?v=1&q=a', withRange: true, savedAt: 1000 },
        { id: b.id, name: 'errors of checkout', search: '?v=1&q=b', withRange: false, savedAt: 1000 },
      ],
      problem: null,
    });
    expect(JSON.parse(kv.getItem(SAVED_KEY)!)).toMatchObject({ v: 1, items: [{ name: 'Alpha' }, { name: 'errors of checkout' }] });

    // Another page reading the same storage sees the same list.
    expect(make(kv).get().items.map((i) => i.name)).toEqual(['Alpha', 'errors of checkout']);

    expect(s.rename(b.id, 'alpha')).toBe(false);
    expect(s.rename(b.id, '  ')).toBe(false);
    expect(s.rename(b.id, 'Checkout errors')).toBe(true);
    s.remove(s.find('ALPHA')!.id);
    expect(make(kv).get().items.map((i) => i.name)).toEqual(['Checkout errors']);
  });

  it('replaces a search saved under the same name, keeping its identity', () => {
    const s = make(new Memory());
    const first = s.save('Errors', '?v=1&q=1', false)!;
    const second = s.save('errors', '?v=1&q=2', true)!;
    expect(second.id).toBe(first.id);
    expect(s.get().items).toEqual([{ id: first.id, name: 'errors', search: '?v=1&q=2', withRange: true, savedAt: 1000 }]);
    expect(s.save('   ', '?v=1', false)).toBeNull();
  });

  it('works for the visit when the storage is blocked', () => {
    const s = make(() => {
      throw new DOMException('denied', 'SecurityError');
    });
    expect(s.get()).toEqual({ items: [], problem: 'unavailable' });
    s.save('a', '?v=1', false);
    expect(s.get()).toMatchObject({ items: [{ name: 'a' }], problem: 'unavailable' });
  });

  it('keeps the change for the visit and says so when the storage is full', () => {
    const kv = new Memory();
    const s = make(kv);
    s.save('a', '?v=1', false);
    kv.failWrites = true;
    s.save('b', '?v=1', false);
    expect(s.get()).toMatchObject({ items: [{ name: 'a' }, { name: 'b' }], problem: 'full' });
    expect(make(kv).get().items.map((i) => i.name)).toEqual(['a']);
    kv.failWrites = false;
    s.save('c', '?v=1', false);
    expect(s.get().problem).toBeNull();
    expect(make(kv).get().items.map((i) => i.name)).toEqual(['a', 'b', 'c']);
  });

  it('never overwrites what it cannot read, or what a newer page wrote', () => {
    for (const [raw, problem] of [
      ['{not json', 'unreadable'],
      ['{"v":2,"items":[]}', 'newer'],
      ['{"items":[]}', 'unreadable'],
    ] as const) {
      const kv = new Memory();
      kv.data.set(SAVED_KEY, raw);
      const s = make(kv);
      expect(s.get()).toEqual({ items: [], problem });
      s.save('mine', '?v=1', false);
      expect(s.get().items.map((i) => i.name)).toEqual(['mine']);
      expect(kv.getItem(SAVED_KEY)).toBe(raw);
    }
  });

  it('drops a malformed entry, not the list', () => {
    const kv = new Memory();
    kv.data.set(SAVED_KEY, JSON.stringify({ v: 1, items: [{ id: 'x', name: 'ok', search: '?v=1', withRange: false, savedAt: 1 }, { id: 'y', name: '' }, 7] }));
    expect(make(kv).get()).toEqual({ items: [{ id: 'x', name: 'ok', search: '?v=1', withRange: false, savedAt: 1 }], problem: null });
  });
});

describe('what is saved and what opening restores', () => {
  const saved: Address = {
    ...defaults(),
    range: { kind: 'absolute', after: 100, before: 200 },
    w: [{ key: 'level', op: 'gte', value: 'warn' }],
    q: 'timeout',
    by: 'resource.attributes.service.name',
    anchor: 't:150000000000',
    rec: 'r1',
    fake: 'small',
    fakenow: '123',
  };
  const current: Address = { ...defaults(), range: { kind: 'relative', seconds: 86400 }, rec: 'r9', fake: 'busy', seed: '7', anchor: 'row-3' };

  it('without the range: no range, no place in time, no lab switches', () => {
    const { address } = decodeAddress(searchToSave(saved, false));
    expect(address).toEqual({ ...defaults(), w: saved.w, q: 'timeout', by: saved.by });
  });

  it('with the range: the range and the place, still no lab switches', () => {
    const { address } = decodeAddress(searchToSave(saved, true));
    expect(address).toEqual({ ...saved, fake: 'default', fakenow: '' });
  });

  it('opening without the range keeps the page range, its open record and its lab switches; the list starts afresh', () => {
    const { address, problems } = addressToOpen({ search: searchToSave(saved, false), withRange: false }, current);
    expect(problems).toEqual([]);
    expect(address).toEqual({ ...current, w: saved.w, q: 'timeout', by: saved.by, anchor: null });
  });

  it('opening with the range restores it all but the lab switches', () => {
    const { address } = addressToOpen({ search: searchToSave(saved, true), withRange: true }, current);
    expect(address).toEqual({ ...saved, fake: 'busy', seed: '7', fakenow: '' });
  });

  it('opening a search written by a newer page says what could not be read', () => {
    const search = encodeAddress({ ...defaults(), q: 'x' }).replace('v=1', 'v=9') + '&order=sideways';
    const { address, problems } = addressToOpen({ search, withRange: false }, current);
    expect(address.q).toBe('x');
    expect(problems).toHaveLength(2);
  });

  it('offers a name made of the conditions and text', () => {
    expect(suggestName(saved)).toBe('level is at least warn, "timeout"');
    expect(suggestName({ ...defaults(), w: [{ key: 'resource.attributes.service.name', op: 'not_in', values: ['a', 'b'] }] })).toBe('service.name is none of a, b (or is missing)');
    expect(suggestName(defaults())).toBe('All logs');
  });
});
