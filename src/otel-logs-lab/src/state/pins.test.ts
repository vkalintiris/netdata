import { describe, expect, it } from 'vitest';
import { PINNED_DEFAULT } from './address';
import { pinsOf, togglePin } from './pins';

describe('pins', () => {
  const has = (paths: string[]) => (p: string) => paths.includes(p);

  it('pinning while the defaults stand keeps only the defaults the range has', () => {
    const present = has(['resource.attributes.host.name']);
    const shown = pinsOf(PINNED_DEFAULT, present).shown;
    expect(togglePin(PINNED_DEFAULT, present, 'attributes.x')).toEqual([...shown, 'attributes.x']);
    expect(pinsOf(togglePin(PINNED_DEFAULT, present, 'attributes.x'), present).absent).toEqual(['attributes.x']);
  });

  it("adds to and removes from the user's own pins as they are", () => {
    expect(togglePin(['level', 'attributes.gone'], has([]), 'attributes.y')).toEqual(['level', 'attributes.gone', 'attributes.y']);
    expect(togglePin(['level', 'attributes.y'], has([]), 'attributes.y')).toEqual(['level']);
  });
});
