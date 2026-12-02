import { describe, expect, it } from 'vitest';
import { decodeAddress, defaults, type Address } from '../../state/address';
import { copyText, hasLiveChoice, linkSearch } from './link';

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

  it('while live, the exact link takes the range at the page\'s now, not at the instant the question was asked', () => {
    const later = NOW + 600_000;
    const before = Math.floor(later / 1000) + 1;
    expect(decodeAddress(linkSearch(state(a), 'exact', later)).address.range).toEqual({ kind: 'absolute', after: before - 900, before });
    // Paused (or oldest first), the page shows the question's window: the link keeps it.
    const asked = Math.floor(NOW / 1000) + 1;
    expect(decodeAddress(linkSearch(state({ ...a, paused: true }), 'exact', later)).address.range).toEqual({ kind: 'absolute', after: asked - 900, before: asked });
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

describe('copying to the clipboard', () => {
  const put = (writeText: (t: string) => Promise<void>) => Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });

  it('is true when the write settles, false when it is refused or never settles', async () => {
    put(async () => {});
    expect(await copyText('a', 20)).toBe(true);
    put(async () => {
      throw new Error('denied');
    });
    expect(await copyText('a', 20)).toBe(false);
    put(() => new Promise(() => {}));
    expect(await copyText('a', 20)).toBe(false);
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
  });
});
