import { describe, expect, it } from 'vitest';
import type { Condition, FieldInfo } from '../../api/wire';
import { chooseOp, conditionOf, fieldOptions, opOptions, placeCondition, stepBack, valueOptions, type Draft } from './builder';
import { describeText } from './TextBox';
import { marksFor, type Outcome } from './outcome';

const f = (key: string, services: number, kinds: FieldInfo['kinds'] = ['str']): FieldInfo => ({ key, kinds, class: 'low', services });

const FIELDS = [
  f('resource.attributes.service.name', 36),
  f('level', 36),
  f('attributes.http.route', 20),
  f('attributes.http.response.status_code', 20, ['int']),
  f('body.route', 3),
  f('scope.name', 36),
];

describe('field names', () => {
  // The search itself belongs to `state/fieldnames.ts`; here it is a plain filter in the list's order.
  const names = { names: FIELDS, search: (t: string) => FIELDS.filter((x) => x.key.includes(t)) };

  it('groups options by level and offers a typed full path not in the list', () => {
    expect(fieldOptions(names, 'ro')).toEqual([
      { kind: 'heading', label: 'Record attributes' },
      { kind: 'field', path: 'attributes.http.route', info: FIELDS[2] },
      { kind: 'heading', label: 'Body' },
      { kind: 'field', path: 'body.route', info: FIELDS[4] },
    ]);
    expect(fieldOptions(names, 'attributes.user.id')).toEqual([{ kind: 'field', path: 'attributes.user.id', info: null }]);
  });
});

describe('operators and values', () => {
  it('offers the operators that fit the kinds', () => {
    const ops = (key: string, kinds: FieldInfo['kinds'], text = '') => opOptions(key, kinds, text).map((o) => (o.kind === 'op' ? o.op : null));
    expect(ops('attributes.http.response.status_code', ['int'])).toEqual(['in', 'not_in', 'gt', 'gte', 'lt', 'lte']);
    expect(ops('attributes.http.route', ['str'])).toEqual(['in', 'not_in', 'contains', 'regex']);
    expect(ops('trace_id', ['bytes'])).toEqual(['in']);
    expect(ops('attributes.http.route', ['str'], 'match')).toEqual(['regex']);
  });

  it('offers the typed text, the suggestions and "no value" for the list operators', () => {
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'attributes.http.route', op: 'in', values: ['/pay'], text: '/p' };
    expect(valueOptions(d, ['/pay', '/play'])).toEqual([
      { kind: 'value', value: '/p', selected: false, typed: true },
      { kind: 'value', value: '/pay', selected: true, typed: false },
      { kind: 'value', value: '/play', selected: false, typed: false },
      { kind: 'value', value: null, selected: false, typed: false },
    ]);
    expect(valueOptions({ ...d, op: 'contains', values: [], text: '' }, ['/pay'])).toEqual([{ kind: 'value', value: '/pay', selected: false, typed: false }]);
  });

  it('completes level from its fixed list, with unknown and no value only in the lists', () => {
    const vals = (op: 'in' | 'gte') => valueOptions({ stage: 'value', key: 'level', op, values: [], text: '' }, []).map((o) => (o.kind === 'value' ? o.value : 'x'));
    expect(vals('in')).toEqual(['trace', 'debug', 'info', 'warn', 'error', 'fatal', 'unknown', null]);
    expect(vals('gte')).toEqual(['trace', 'debug', 'info', 'warn', 'error', 'fatal']);
  });
});

describe('making and placing a condition', () => {
  const where: Condition[] = [
    { key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] },
    { key: 'level', op: 'gte', value: 'warn' },
  ];

  it('starts a list operator from the same condition when there is one', () => {
    expect(chooseOp('resource.attributes.service.name', 'in', where)).toEqual({
      draft: { stage: 'value', key: 'resource.attributes.service.name', op: 'in', values: ['checkout'], text: '' },
      editing: where[0],
    });
    expect(chooseOp('resource.attributes.service.name', 'not_in', where).editing).toBeNull();
  });

  it.each([
    ['set with picked values', { stage: 'value', key: 'k', op: 'in', values: ['a', null], text: '' }, undefined, { condition: { key: 'k', op: 'in', values: ['a', null] } }],
    ['set from the typed text', { stage: 'value', key: 'k', op: 'not_in', values: [], text: 'b' }, undefined, { condition: { key: 'k', op: 'not_in', values: ['b'] } }],
    ['set with nothing', { stage: 'value', key: 'k', op: 'in', values: [], text: '' }, undefined, { error: 'Choose or type a value.' }],
    ['number', { stage: 'value', key: 'attributes.code', op: 'gte', values: [], text: '500' }, undefined, { condition: { key: 'attributes.code', op: 'gte', value: '500' } }],
    ['not a number', { stage: 'value', key: 'attributes.code', op: 'gte', values: [], text: 'x' }, undefined, { error: 'A number.' }],
    ['level', { stage: 'value', key: 'level', op: 'gte', values: [], text: '' }, 'error', { condition: { key: 'level', op: 'gte', value: 'error' } }],
    ['not a level', { stage: 'value', key: 'level', op: 'lt', values: [], text: 'loud' }, undefined, { error: 'A level: trace, debug, info, warn, error, fatal.' }],
  ] as const)('%s', (_n, d, extra, want) => {
    expect(conditionOf(structuredClone(d) as unknown as Extract<Draft, { stage: 'value' }>, extra)).toEqual(want);
  });

  it('places in place of the edited one, or of its slot, else at the end', () => {
    const svc2: Condition = { key: 'resource.attributes.service.name', op: 'not_in', values: ['cart'] };
    expect(placeCondition(where, svc2, where[0]!)).toEqual([svc2, where[1]]);
    expect(placeCondition(where, svc2, null)).toEqual([svc2, where[1]]);
    const lvl: Condition = { key: 'level', op: 'in', values: ['error'] };
    expect(placeCondition(where, lvl, where[1]!)).toEqual([where[0], lvl]);
    const route: Condition = { key: 'attributes.http.route', op: 'contains', value: 'pay' };
    expect(placeCondition(where, route, null)).toEqual([...where, route]);
    // Edited into a slot another condition holds: that one goes, so one per key and family stays true.
    expect(placeCondition(where, { key: 'level', op: 'gt', value: 'info' }, where[0]!)).toEqual([{ key: 'level', op: 'gt', value: 'info' }]);
  });

  it('steps back a value, then the operator, then the field', () => {
    let d: Draft | null = { stage: 'value', key: 'k', op: 'in', values: ['a'], text: '' };
    const seen: (Draft | null)[] = [];
    for (let i = 0; i < 4 && d; i++) seen.push((d = stepBack(d)));
    expect(seen).toEqual([
      { stage: 'value', key: 'k', op: 'in', values: [], text: '' },
      { stage: 'op', key: 'k', text: '' },
      { stage: 'field', text: 'k' },
      null,
    ]);
  });
});

describe('marks from the answers', () => {
  const where: Condition[] = [
    { key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] },
    { key: 'attributes.user.id', op: 'regex', value: '(' },
  ];
  const text = { value: 'timeout', match: 'contains', scope: 'body' } as const;
  const o = (patch: Partial<Outcome>): Outcome => ({ query: { after: 0, before: 1, where, text }, searched: [], refusal: null, ...patch });

  it('marks searched keys and the refused condition by the pointer', () => {
    const m = marksFor(where, text, [
      o({ searched: ['text', 'attributes.user.id'] }),
      o({ refusal: { message: 'the regular expression does not compile', at: '/query/where/1/value' } }),
    ]);
    expect([...m.searched]).toEqual(['text', 'attributes.user.id']);
    expect([...m.refused]).toEqual([['regex,attributes.user.id,(', 'the regular expression does not compile']]);
    expect([m.textRefused, m.other]).toEqual([null, null]);
  });

  it('ignores answers to another query and tells text and other refusals apart', () => {
    expect(marksFor(where.slice(0, 1), text, [o({ searched: ['text'] })]).searched.size).toBe(0);
    const m = marksFor(where, text, [o({ refusal: { message: 'bad', at: '/query/text/value' } }), o({ refusal: { message: 'odd', at: '/limit' } })]);
    expect([m.textRefused, m.other]).toEqual(['bad', 'odd']);
  });
});

describe('free text', () => {
  it('says what is searched', () => {
    expect(describeText('timeout', 'body', 'contains')).toMatch(/^Looks for “timeout” inside the body .* ignoring case\. .*slower over long ranges\. Field names are not searched\./);
    expect(describeText('abc', 'all', 'equals')).toMatch(/^Looks for a value of any field that is exactly “abc”\. .*fast\./);
  });
});
