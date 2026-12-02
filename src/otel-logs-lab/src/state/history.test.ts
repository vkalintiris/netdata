import { describe, expect, it } from 'vitest';
import { decodeAddress } from './address';
import { AddressStore, type AddressHost } from './store';
import { rowsStore } from './rows';

/** A history of entries with the opener tag, as the browser keeps them. */
function browser(search = '?v=1') {
  const h = {
    entries: [{ search, opener: null as string | null }],
    at: 0,
    pop: null as null | (() => void),
    search: () => h.entries[h.at]!.search,
    write(s: string, mode: 'push' | 'replace', opener: string | null = null) {
      if (mode === 'push') {
        h.entries = h.entries.slice(0, h.at + 1);
        h.entries.push({ search: s, opener });
        h.at++;
      } else h.entries[h.at] = { search: s, opener };
    },
    onPop(l: () => void) {
      h.pop = l;
      return () => {};
    },
    now: () => 1_000_000,
    opener: () => h.entries[h.at]!.opener,
    back() {
      h.at--;
      h.pop!();
    },
  };
  return h satisfies AddressHost;
}

const rec = (e: { search: string }) => decodeAddress(e.search).address.rec;

describe('history of opening a record, the around view and views over the list', () => {
  it('opening adds a step, moving replaces, closing goes back to the step before the opening', () => {
    const h = browser();
    const s = new AddressStore(h);
    s.set('record', { rec: 'a' });
    s.set('record', { rec: 'b' });
    expect(h.entries.map(rec)).toEqual([null, 'b']);
    // A change made while it is open replaces the top step, and is kept when closing goes back.
    s.set('fields', { open: ['attributes.x'] });
    s.set('record', { rec: null });
    expect(h.at).toBe(0);
    expect(h.entries[0]!.search).toBe(h.search());
    expect(s.get().address).toMatchObject({ rec: null, open: ['attributes.x'] });
  });

  it('closing replaces when another step came after the opening', () => {
    const h = browser();
    const s = new AddressStore(h);
    s.set('record', { rec: 'a' });
    s.set('query', { q: 'x' });
    s.set('record', { rec: null });
    expect(h.entries.map(rec)).toEqual([null, 'a', null]);
    expect(h.at).toBe(2);
  });

  it('the around view and a view over the list open as steps of their own', () => {
    const h = browser();
    const s = new AddressStore(h);
    s.set('record', { rec: 'a' });
    s.set('record', { around: 'a' });
    s.set('frame', { lv: 'similar' });
    expect(h.entries).toHaveLength(4);
    s.set('frame', { lv: null });
    expect(h.at).toBe(2);
    s.set('record', { rec: null, around: null });
    expect(h.at).toBe(1);
    expect(s.get().address).toMatchObject({ rec: null, around: null, lv: null });
  });
});

describe('the place in time across a change of the question', () => {
  // now() is 1,000,000 ms: an hour's range is [-2,600, 1,000) s.
  const at = (s: number) => `t:${BigInt(s) * 1_000_000_000n + 5n}`;

  it('a change of conditions or text keeps a time anchor; a row anchor becomes its row time', () => {
    const s = new AddressStore(browser(`?v=1&anchor=${at(500)}`));
    s.set('query', { w: [{ key: 'level', op: 'in', values: ['error'] }] });
    expect(s.get().address.anchor).toBe(at(500));
    s.set('query', { q: 'x' });
    expect(s.get().address.anchor).toBe(at(500));

    rowsStore().publish('k', [{ row: { id: 'row-1', t: '500000000007' } as never, resource: [] as never, scope: {} as never }]);
    s.setMany({ list: { anchor: 'row-1' } });
    s.set('query', { w: [] });
    expect(s.get().address.anchor).toBe('t:500000000007');
    rowsStore().clear();
  });

  it('a row anchor whose time is unknown is dropped by a change of conditions', () => {
    const s = new AddressStore(browser('?v=1&anchor=gone-row'));
    s.set('query', { q: 'x' });
    expect(s.get().address.anchor).toBeNull();
  });

  it('a change of range keeps the anchor when the new window holds its time, else drops it', () => {
    const s = new AddressStore(browser(`?v=1&anchor=${at(500)}`));
    s.set('time', { range: { kind: 'absolute', after: 400, before: 600 } });
    expect(s.get().address.anchor).toBe(at(500));
    s.set('time', { range: { kind: 'absolute', after: 600, before: 700 } });
    expect(s.get().address.anchor).toBeNull();
  });

  it('a write that sets the anchor itself is not changed', () => {
    const s = new AddressStore(browser(`?v=1&anchor=${at(500)}`));
    s.setMany({ time: { range: { kind: 'absolute', after: 0, before: 100 } }, list: { anchor: at(50) } });
    expect(s.get().address.anchor).toBe(at(50));
  });
});
