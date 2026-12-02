import { describe, expect, it } from 'vitest';
import type { Condition } from '../api/wire';
import {
  ADDRESS_VERSION,
  PARAMS,
  PARAM_NAMES,
  changeOf,
  decodeAddress,
  decodeCondition,
  defaults,
  encodeAddress,
  encodeCondition,
  linkAddress,
  resolveRange,
  type Address,
} from './address';
import { AddressStore, type AddressHost } from './store';

const NASTY = ['a,b', 'say "hi"', "it's", 'ünïcødé ✓ 日本', 'k=v', 'a&b', '#frag', 'line1\nline2', '!', '!0', '!!,', ' ', '', '%41', '+', '?x=1'];

describe('conditions survive any character', () => {
  const cases: Record<string, Condition> = {
    'in with nasty values': { key: 'attributes.q', op: 'in', values: NASTY },
    'in with no value': { key: 'attributes.q', op: 'in', values: [null, 'x', null] },
    'not_in null': { key: 'resource.attributes.service.name', op: 'not_in', values: [null] },
    'regex with commas': { key: 'body', op: 'regex', value: 'a{1,3},!b' },
    'key with odd characters': { key: 'attributes.a,b!c', op: 'contains', value: 'x' },
    'level bound': { key: 'level', op: 'gte', value: 'warn' },
  };
  for (const [name, c] of Object.entries(cases))
    it(name, () => {
      expect(decodeCondition(encodeCondition(c))).toEqual(c);
    });

  it('rejects what it cannot read', () => {
    expect(() => decodeCondition('nope,k,v')).toThrow();
    expect(() => decodeCondition('in,k')).toThrow();
    expect(() => decodeCondition('gt,k,1,2')).toThrow();
    expect(() => decodeCondition('in,k,a!x')).toThrow();
  });
});

describe('the address', () => {
  const full: Address = {
    ...defaults(),
    range: { kind: 'absolute', after: 1764547200, before: 1764633600 },
    zone: 'utc',
    paused: true,
    w: [
      { key: 'resource.attributes.service.name', op: 'in', values: NASTY },
      { key: 'attributes.user.id', op: 'not_in', values: [null] },
    ],
    q: 'timeout, "quoted" & #hash\nnext ✓',
    qs: 'all',
    qm: 'equals',
    by: 'resource.attributes.k8s.namespace.name',
    pin: [],
    open: ['attributes.http.route', 'a,b'],
    view: 'table',
    cols: ['body.user.name'],
    order: 'oldest',
    anchor: 't:1764633599123456789',
    rec: '1764633599123456789.3.0',
    around: 'pod',
  };

  it('round-trips every parameter, with any character', () => {
    const decoded = decodeAddress(encodeAddress(full));
    expect(decoded.problems).toEqual([]);
    expect(decoded.address).toEqual(full);
  });

  it('leaves defaults out and writes the version', () => {
    expect(encodeAddress(defaults())).toBe(`?v=${ADDRESS_VERSION}`);
  });

  it('tells an emptied list from its default', () => {
    expect(decodeAddress(encodeAddress({ ...defaults(), pin: [] })).address.pin).toEqual([]);
    expect(decodeAddress(encodeAddress(defaults())).address.pin).toEqual(PARAMS.pin.default);
  });

  it('keeps unknown parameters and reads newer or broken addresses without failing', () => {
    const d = decodeAddress('?v=7&range=2h&future=x%2Cy&order=sideways&w=bogus&q=ok');
    expect(d.version).toBe(7);
    expect(d.unknown).toEqual([['future', 'x,y']]);
    expect(d.address.range).toEqual({ kind: 'relative', seconds: 7200 });
    expect(d.address.order).toBe('newest');
    expect(d.address.w).toEqual([]);
    expect(d.address.q).toBe('ok');
    expect(d.problems).toHaveLength(3);
    expect(encodeAddress(d.address, d.unknown)).toContain('future=x%2Cy');
  });

  it('keeps the four orders of services at a glance', () => {
    for (const ss of ['volume', 'name', 'errors', 'errorShare'] as const) expect(decodeAddress(encodeAddress({ ...defaults(), ss })).address.ss).toBe(ss);
    expect(decodeAddress('?ss=share').problems).toHaveLength(1);
  });

  it('a link without a version is read as the current one', () => {
    expect(decodeAddress('?range=15m').problems).toEqual([]);
  });

  it('every parameter has an owner and a history mode', () => {
    for (const k of PARAM_NAMES) {
      expect(PARAMS[k].owner).toBeTruthy();
      expect(['push', 'replace']).toContain(PARAMS[k].history);
    }
    const pushed = PARAM_NAMES.filter((k) => PARAMS[k].history === 'push');
    expect(pushed).toEqual(['range', 'w', 'q', 'qs', 'qm']);
  });

  it('a change of the question pushes; anything else replaces', () => {
    const a = defaults();
    expect(changeOf(a, { ...a, q: 'x' }).mode).toBe('push');
    expect(changeOf(a, { ...a, rec: 'id', open: ['k'] }).mode).toBe('replace');
    expect(changeOf(a, { ...a, w: [...a.w] }).mode).toBeNull();
  });

  it('copy link makes a relative range absolute', () => {
    const now = Date.UTC(2026, 11, 1, 10, 0, 0, 500);
    const l = linkAddress({ ...defaults(), range: { kind: 'relative', seconds: 900 } }, now, 'row-1');
    const before = Math.floor(now / 1000) + 1;
    expect(l.range).toEqual({ kind: 'absolute', after: before - 900, before });
    expect(l.anchor).toBe('row-1');
    expect(resolveRange(l.range, now + 1_000_000)).toEqual({ after: before - 900, before });
  });
});

describe('the store', () => {
  function host(search = '') {
    const h = {
      search: () => h.current,
      current: search,
      writes: [] as [string, string][],
      pop: null as null | (() => void),
      t: 1_000_000,
      write(s: string, mode: 'push' | 'replace') {
        h.writes.push([mode, s]);
        h.current = s;
      },
      onPop(l: () => void) {
        h.pop = l;
        return () => {};
      },
      now: () => h.t,
    };
    return h satisfies AddressHost;
  }

  it('lets an owner write only its parameters', () => {
    const s = new AddressStore(host());
    expect(() => s.set('list', { rec: 'x' } as never)).toThrow(/belongs to record/);
    s.set('record', { rec: 'x' });
    expect(s.get().address.rec).toBe('x');
  });

  it('resolves a relative range against the fake plugin\'s frozen clock when there is one', () => {
    const s = new AddressStore(host('?range=15m&fakenow=1796020496789'));
    expect(s.get().window).toEqual({ after: 1796020497 - 900, before: 1796020497 });
  });

  it('resolves a relative range once per question, and again on back', () => {
    const h = host('?range=15m');
    const s = new AddressStore(h);
    const first = s.get().window;
    h.t += 60_000;
    s.set('list', { view: 'table' });
    expect(s.get().window).toEqual(first);
    s.set('query', { q: 'x' });
    expect(s.get().window).toEqual(first);
    expect(h.writes.map(([m]) => m)).toEqual(['replace', 'push']);
    h.current = '?range=15m';
    h.pop!();
    expect(s.get().window.before).toBe(first.before + 60);
    expect(s.get().address.q).toBe('');
  });
});

describe('round 4 parameters', () => {
  it('round-trips the services view and the view over the list, "no service name" included', async () => {
    const { decodeAddress, encodeAddress, defaults } = await import('./address');
    const a = { ...defaults(), lv: 'similar', ss: 'name' as const, sd: 'asc' as const, sq: 'a,b!', sx: ['api', null, 'x,y', ''] };
    expect(decodeAddress(encodeAddress(a)).address).toEqual(a);
    expect(encodeAddress(defaults())).toBe('?v=1');
  });
});
