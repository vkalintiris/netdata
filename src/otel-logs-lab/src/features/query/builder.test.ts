import { describe, expect, it } from 'vitest';
import type { Condition, FieldInfo } from '../../api/wire';
import { chooseOp, clashWords, comparisonNote, conditionOf, COUNTED_OPTIONS_LIMIT, countedOverflow, fieldOptions, kindsOf, missingWords, opOptions, stepBack, valueOptions, type Draft } from './builder';
import { describeText } from './TextBox';
import { servicesWords } from './ConditionBuilder';

const sv = (...values: string[]) => values.map((value) => ({ value, cut: false }));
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
    expect(ops('attributes.http.route', ['str'])).toEqual(['in', 'not_in', 'contains', 'regex', 'gt', 'gte', 'lt', 'lte']);
    expect(ops('trace_id', ['bytes'])).toEqual(['in']);
    expect(ops('attributes.http.route', ['str'], 'match')).toEqual(['regex']);
  });

  it('offers the typed text, the suggestions and "no value" for the list operators', () => {
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'attributes.http.route', op: 'in', values: ['/pay'], text: '/p' };
    expect(valueOptions(d, sv('/pay', '/play'))).toEqual([
      { kind: 'value', value: '/p', selected: false, typed: true },
      { kind: 'value', value: '/pay', selected: true, typed: false },
      { kind: 'value', value: '/play', selected: false, typed: false },
      { kind: 'value', value: null, selected: false, typed: false },
    ]);
    expect(valueOptions({ ...d, op: 'contains', values: [], text: '' }, sv('/pay'))).toEqual([{ kind: 'value', value: '/pay', selected: false, typed: false }]);
  });

  it('offers the counted values of an open field with their counts, instead of the suggestions', () => {
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'attributes.http.route', op: 'in', values: [], text: 'a' };
    const counted = { values: [['/pay', 40], ['/cart', 12], ['/home', 3]] as [string, number][], null: 7 };
    expect(valueOptions(d, sv('/ignored'), counted)).toEqual([
      { kind: 'value', value: 'a', selected: false, typed: true },
      { kind: 'value', value: '/pay', selected: false, typed: false, count: 40 },
      { kind: 'value', value: '/cart', selected: false, typed: false, count: 12 },
      { kind: 'value', value: null, selected: false, typed: false, count: 7 },
    ]);
  });

  it('completes partial counts with the suggestions they lack, as one list', () => {
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'attributes.user.id', op: 'in', values: [], text: '' };
    const counted = { values: [['u1', 5], ['u2', 3]] as [string, number][], null: 2, partial: true };
    expect(valueOptions(d, sv('u2', 'u9'), counted)).toEqual([
      { kind: 'value', value: 'u1', selected: false, typed: false, count: 5 },
      { kind: 'value', value: 'u2', selected: false, typed: false, count: 3 },
      { kind: 'value', value: 'u9', selected: false, typed: false },
      { kind: 'value', value: null, selected: false, typed: false, count: 2 },
    ]);
  });

  it('never offers the start of longer values for a list operator; contains takes it as text', () => {
    const suggestions = [
      { value: 'https://a/', cut: true },
      { value: 'https://b', cut: false },
    ];
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'attributes.url.full', op: 'in', values: [], text: '' };
    expect(valueOptions(d, suggestions).map((o) => (o.kind === 'value' ? o.value : 'x'))).toEqual(['https://b', null]);
    expect(valueOptions({ ...d, op: 'contains' }, suggestions)).toEqual([
      { kind: 'value', value: 'https://a/', selected: false, typed: false, cut: true },
      { kind: 'value', value: 'https://b', selected: false, typed: false },
    ]);
    expect(conditionOf({ ...d, op: 'contains' }, 'https://a/')).toEqual({ condition: { key: 'attributes.url.full', op: 'contains', value: 'https://a/' } });
  });

  it('offers no values for the id fields, which have no completion', () => {
    expect(valueOptions({ stage: 'value', key: 'trace_id', op: 'in', values: [], text: '' }, sv('ignored'))).toEqual([{ kind: 'value', value: null, selected: false, typed: false }]);
  });

  it('offers comparisons for every field, and text operators where fields reports text', () => {
    const ops = (key: string, fields: FieldInfo[]) => opOptions(key, kindsOf(key, fields), '').map((o) => (o.kind === 'op' ? o.op : null));
    const all = ['in', 'not_in', 'contains', 'regex', 'gt', 'gte', 'lt', 'lte'];
    expect(ops('severity_number', [f('severity_number', 3, ['str'])])).toEqual(all);
    expect(ops('severity_number', [f('severity_number', 3, ['int'])])).toEqual(['in', 'not_in', 'gt', 'gte', 'lt', 'lte']);
    // Not listed (yet): every operator.
    expect(ops('severity_number', [])).toEqual(all);
  });

  it('says under a comparison that it compares numbers', () => {
    expect(comparisonNote('attributes.code', 'gte')).toBe('Compared as numbers: type a number. Records whose value is not a number never match.');
    expect([comparisonNote('level', 'gte'), comparisonNote('attributes.code', 'in'), comparisonNote('attributes.code', 'contains')]).toEqual([null, null, null]);
  });

  it('offers at most a page of counted values and says when more match', () => {
    const values: [string, number][] = [];
    for (let i = 0; i < COUNTED_OPTIONS_LIMIT + 5; i++) values.push([`v${i}`, 100 - i]);
    const counted = { values, null: 0 };
    const d: Extract<Draft, { stage: 'value' }> = { stage: 'value', key: 'k', op: 'in', values: [], text: '' };
    // The counted values, then "no value".
    expect(valueOptions(d, [], counted)).toHaveLength(COUNTED_OPTIONS_LIMIT + 1);
    expect([countedOverflow(counted, ''), countedOverflow(counted, 'v5')]).toEqual([true, false]);
  });

  it('says in one line which files a value search left out', () => {
    expect(
      missingWords([
        { kind: 'remote_unavailable', files: 4 },
        { kind: 'source_failed', files: 1, detail: 'corrupt' },
        { kind: 'remote_unavailable', files: 1 },
      ]),
    ).toBe('Some values may be missing: 5 files in remote storage were not searched; 1 file could not be read.');
    expect(missingWords([])).toBeNull();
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

  it('opens the condition of the same key and family for editing, under the chosen operator', () => {
    expect(chooseOp('resource.attributes.service.name', 'in', where)).toEqual({
      draft: { stage: 'value', key: 'resource.attributes.service.name', op: 'in', values: ['checkout'], text: '' },
      editing: where[0],
      clash: true,
    });
    // Another operator of the family: the values stay, nothing is replaced unseen.
    expect(chooseOp('resource.attributes.service.name', 'not_in', where)).toEqual({
      draft: { stage: 'value', key: 'resource.attributes.service.name', op: 'not_in', values: ['checkout'], text: '' },
      editing: where[0],
      clash: true,
    });
    expect(chooseOp('level', 'lte', where)).toEqual({ draft: { stage: 'value', key: 'level', op: 'lte', values: [], text: '' }, editing: null, clash: false });
    expect(chooseOp('level', 'gt', where)).toEqual({ draft: { stage: 'value', key: 'level', op: 'gt', values: [], text: 'warn' }, editing: where[1], clash: true });
    // The condition being edited is no clash: its values move to the new operator.
    expect(chooseOp('level', 'gt', where, where[1]!)).toEqual({ draft: { stage: 'value', key: 'level', op: 'gt', values: [], text: 'warn' }, editing: where[1], clash: false });
    expect(chooseOp('attributes.http.route', 'contains', where)).toEqual({ draft: { stage: 'value', key: 'attributes.http.route', op: 'contains', values: [], text: '' }, editing: null, clash: false });
    expect(clashWords('resource.attributes.service.name')).toBe('service.name already has a condition of this kind: editing it.');
  });

  it.each([
    ['set with picked values', { stage: 'value', key: 'k', op: 'in', values: ['a', null], text: '' }, undefined, { condition: { key: 'k', op: 'in', values: ['a', null] } }],
    ['set from the typed text', { stage: 'value', key: 'k', op: 'not_in', values: [], text: 'b' }, undefined, { condition: { key: 'k', op: 'not_in', values: ['b'] } }],
    ['set: chosen values and the typed text', { stage: 'value', key: 'k', op: 'in', values: ['a'], text: 'b' }, undefined, { condition: { key: 'k', op: 'in', values: ['a', 'b'] } }],
    ['set: a picked option leaves the typed text', { stage: 'value', key: 'k', op: 'in', values: [], text: 'b' }, 'bb', { condition: { key: 'k', op: 'in', values: ['bb'] } }],
    ['set with nothing', { stage: 'value', key: 'k', op: 'in', values: [], text: '' }, undefined, { error: 'Choose or type a value.' }],
    ['number', { stage: 'value', key: 'attributes.code', op: 'gte', values: [], text: '500' }, undefined, { condition: { key: 'attributes.code', op: 'gte', value: '500' } }],
    ['not a number', { stage: 'value', key: 'attributes.code', op: 'gte', values: [], text: 'x' }, undefined, { error: 'Type a number: a comparison needs one (such as 42 or 1.5).' }],
    // The plugin refuses a number with a space or in hexadecimal: the builder says so before sending.
    ['a number the plugin does not read', { stage: 'value', key: 'attributes.code', op: 'gte', values: [], text: ' 12' }, undefined, { error: 'Type a number: a comparison needs one (such as 42 or 1.5).' }],
    ['level', { stage: 'value', key: 'level', op: 'gte', values: [], text: '' }, 'error', { condition: { key: 'level', op: 'gte', value: 'error' } }],
    ['not a level', { stage: 'value', key: 'level', op: 'lt', values: [], text: 'loud' }, undefined, { error: 'A level: trace, debug, info, warn, error, fatal.' }],
  ] as const)('%s', (_n, d, extra, want) => {
    expect(conditionOf(structuredClone(d) as unknown as Extract<Draft, { stage: 'value' }>, extra)).toEqual(want);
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

describe('free text', () => {
  it.each([
    ['timeout', 'body', 'contains', 'Searches the body for “timeout”, ignoring case: slower over long ranges.'],
    ['abc', 'all', 'equals', 'Searches every field for a value that is exactly “abc”: fast.'],
    ['', 'all', 'contains', 'Searches every field for text, ignoring case: slower over long ranges.'],
  ] as const)('says what is searched for %s, %s, %s', (v, scope, match, want) => {
    expect(describeText(v, scope, match)).toBe(want);
  });
});

describe('services words', () => {
  it.each([
    ['resource.attributes.service.name', 35, 36, '35 named; 1 without a name'],
    ['resource.attributes.service.name', 36, 36, 'all 36 services'],
    ['attributes.http.route', 20, 36, 'in 20 of 36 services'],
    ['attributes.http.route', 36, 36, 'in all 36 services'],
    ['attributes.http.route', 1, 1, 'in the only service'],
    ['resource.attributes.service.name', 1, 1, 'the only service'],
  ])('%s in %i of %i', (key, n, total, want) => expect(servicesWords(key, n, total)).toBe(want));
});
