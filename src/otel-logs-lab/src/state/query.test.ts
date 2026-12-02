import { describe, expect, it } from 'vitest';
import type { Condition } from '../api/wire';
import { describeCondition, exclude, include, onlyThis, operatorsFor, replaceCondition } from './query';

const K = 'attributes.http.route';

describe('the value menu edits', () => {
  const cases: Record<string, { from: Condition[]; act: (w: Condition[]) => Condition[]; to: Condition[] }> = {
    'include into nothing': { from: [], act: (w) => include(w, K, 'a'), to: [{ key: K, op: 'in', values: ['a'] }] },
    'include adds to in': { from: [{ key: K, op: 'in', values: ['a'] }], act: (w) => include(w, K, 'b'), to: [{ key: K, op: 'in', values: ['a', 'b'] }] },
    'include takes out of not_in': {
      from: [{ key: K, op: 'not_in', values: ['a', 'b'] }],
      act: (w) => include(w, K, 'a'),
      to: [{ key: K, op: 'not_in', values: ['b'] }],
    },
    'include of the last excluded removes the condition': {
      from: [{ key: K, op: 'not_in', values: ['a'] }],
      act: (w) => include(w, K, 'a'),
      to: [],
    },
    'exclude adds to not_in': { from: [{ key: K, op: 'not_in', values: [null] }], act: (w) => exclude(w, K, 'a'), to: [{ key: K, op: 'not_in', values: [null, 'a'] }] },
    'exclude of the last included becomes not_in': {
      from: [{ key: K, op: 'in', values: ['a'] }],
      act: (w) => exclude(w, K, 'a'),
      to: [{ key: K, op: 'not_in', values: ['a'] }],
    },
    'only this replaces the set condition, keeps others': {
      from: [
        { key: K, op: 'not_in', values: ['x'] },
        { key: K, op: 'contains', value: 'api' },
      ],
      act: (w) => onlyThis(w, K, null),
      to: [
        { key: K, op: 'in', values: [null] },
        { key: K, op: 'contains', value: 'api' },
      ],
    },
    'contains and regex are different families': {
      from: [{ key: K, op: 'contains', value: 'api' }],
      act: (w) => replaceCondition(w, { key: K, op: 'regex', value: '/api/.*' }),
      to: [
        { key: K, op: 'contains', value: 'api' },
        { key: K, op: 'regex', value: '/api/.*' },
      ],
    },
    'a range is two conditions': {
      from: [{ key: 'attributes.n', op: 'gte', value: '1' }],
      act: (w) => replaceCondition(replaceCondition(w, { key: 'attributes.n', op: 'lt', value: '9' }), { key: 'attributes.n', op: 'gt', value: '2' }),
      to: [
        { key: 'attributes.n', op: 'gt', value: '2' },
        { key: 'attributes.n', op: 'lt', value: '9' },
      ],
    },
  };
  for (const [name, c] of Object.entries(cases)) it(name, () => expect(c.act(c.from)).toEqual(c.to));
});

describe('a chip reads', () => {
  const cases: Record<string, [Condition, { name: string; verb: string; values: (string | null)[]; suffix: string | null; level: string }]> = {
    'is': [{ key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] }, { name: 'service.name', verb: 'is', values: ['checkout'], suffix: null, level: 'resource' }],
    'is one of': [{ key: 'attributes.a', op: 'in', values: ['x', null] }, { name: 'a', verb: 'is one of', values: ['x', null], suffix: null, level: 'attribute' }],
    'is missing': [{ key: 'body.user.id', op: 'in', values: [null] }, { name: 'user.id', verb: 'is missing', values: [], suffix: null, level: 'body' }],
    'is not, or is missing': [{ key: 'attributes.a', op: 'not_in', values: ['x'] }, { name: 'a', verb: 'is not', values: ['x'], suffix: '(or is missing)', level: 'attribute' }],
    'is set': [{ key: 'scope.name', op: 'not_in', values: [null] }, { name: 'scope.name', verb: 'is set', values: [], suffix: null, level: 'scope' }],
    'is at least': [{ key: 'level', op: 'gte', value: 'warn' }, { name: 'level', verb: 'is at least', values: ['warn'], suffix: null, level: 'record' }],
  };
  for (const [name, [c, want]] of Object.entries(cases)) it(name, () => expect(describeCondition(c)).toEqual(want));
});

describe('operators fit the field', () => {
  it('by kind and key', () => {
    expect(operatorsFor('trace_id', ['str'])).toEqual(['in']);
    expect(operatorsFor('attributes.ok', ['bool'])).toEqual(['in', 'not_in', 'gt', 'gte', 'lt', 'lte']);
    expect(operatorsFor('attributes.n', ['int'])).toEqual(['in', 'not_in', 'gt', 'gte', 'lt', 'lte']);
    expect(operatorsFor('attributes.s', ['str'])).toEqual(['in', 'not_in', 'contains', 'regex', 'gt', 'gte', 'lt', 'lte']);
    expect(operatorsFor('level', [])).toEqual(['in', 'not_in', 'gte', 'gt', 'lte', 'lt']);
  });
});
