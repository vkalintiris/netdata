import { describe, expect, it } from 'vitest';
import { decodeAddress, defaults, type Address } from '../../state/address';
import { hasLiveChoice, linkSearch } from './link';

const NOW = 1_796_020_496_789;

function state(a: Partial<Address>, unknown: [string, string][] = []) {
  return { address: { ...defaults(), ...a }, unknown, resolvedAt: NOW };
}

describe('copy link', () => {
  const a: Partial<Address> = {
    range: { kind: 'relative', seconds: 900 },
    w: [{ key: 'resource.attributes.service.name', op: 'in', values: ['a,b', null] }],
    q: 'x & y',
    anchor: 'row-17',
    rec: 'row-20',
  };

  it('makes the range absolute at the instant the page asked, and keeps the list where it is', () => {
    const decoded = decodeAddress(linkSearch(state(a, [['future', '1']]), 'exact'));
    const before = Math.floor(NOW / 1000) + 1;
    expect(decoded.address).toEqual({ ...defaults(), ...a, range: { kind: 'absolute', after: before - 900, before } });
    expect(decoded.unknown).toEqual([['future', '1']]);
    expect(decoded.problems).toEqual([]);
  });

  it('with a live range keeps the range relative and leaves the anchor out', () => {
    expect(hasLiveChoice(state(a))).toBe(true);
    expect(decodeAddress(linkSearch(state(a), 'live')).address).toEqual({ ...defaults(), ...a, anchor: null });
  });

  it('a fixed range has no live choice: both links are the same', () => {
    const fixed = state({ ...a, range: { kind: 'absolute', after: 10, before: 20 } });
    expect(hasLiveChoice(fixed)).toBe(false);
    expect(linkSearch(fixed, 'live')).toBe(linkSearch(fixed, 'exact'));
  });
});
