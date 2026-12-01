import { describe, expect, it } from 'vitest';
import { LEVEL_LOOK, levelOf, levelRank } from './level';
import { fieldLevel, shortName } from './fieldpath';

describe('the level table of design 2.5', () => {
  const cases: Record<string, [number | undefined, string | undefined, string | null]> = {
    'number wins': [17, 'info', 'error'],
    'number edges': [24, undefined, 'fatal'],
    'number out of range falls to text': [30, 'Warning', 'warn'],
    'number out of range, no text': [0, undefined, 'unknown'],
    'text, any case': [undefined, 'ERR', 'error'],
    'notice is info': [undefined, 'notice', 'info'],
    'informational': [undefined, 'Informational', 'info'],
    'panic is fatal': [undefined, 'panic', 'fatal'],
    'alert is fatal': [undefined, 'ALERT', 'fatal'],
    'verbose is trace': [undefined, 'verbose', 'trace'],
    'dbg': [undefined, 'dbg', 'debug'],
    'unrecognised text': [undefined, 'SEVERE', 'unknown'],
    'nothing sent': [undefined, undefined, null],
  };
  for (const [name, [n, t, want]] of Object.entries(cases)) it(name, () => expect(levelOf(n, t)).toBe(want));

  it('orders recognised levels only', () => {
    expect(levelRank('trace')).toBe(0);
    expect(levelRank('fatal')).toBe(5);
    expect(levelRank('unknown')).toBeNull();
  });

  it('every level has a letter and a name besides its colour', () => {
    const letters = Object.values(LEVEL_LOOK).map((l) => l.letter);
    expect(new Set(letters).size).toBe(letters.length);
    for (const l of Object.values(LEVEL_LOOK)) expect(l.name).toBeTruthy();
  });
});

describe('field paths', () => {
  it('level and short name', () => {
    expect([fieldLevel('resource.attributes.k8s.pod.name'), shortName('resource.attributes.k8s.pod.name')]).toEqual(['resource', 'k8s.pod.name']);
    expect([fieldLevel('scope.attributes.x'), shortName('scope.attributes.x')]).toEqual(['scope', 'x']);
    expect([fieldLevel('scope.name'), shortName('scope.name')]).toEqual(['scope', 'scope.name']);
    expect([fieldLevel('body'), shortName('body')]).toEqual(['body', 'body']);
    expect([fieldLevel('body.user.id'), shortName('body.user.id')]).toEqual(['body', 'user.id']);
    expect([fieldLevel('severity_text'), shortName('severity_text')]).toEqual(['record', 'severity_text']);
  });
});
