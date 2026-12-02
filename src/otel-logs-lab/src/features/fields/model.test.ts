import { describe, expect, it } from 'vitest';
import type { Condition, Row } from '../../api/wire';
import type { LoadedRow, LoadedRows } from '../../state/rows';
import {
  filterValues,
  groupNames,
  hasConditionOn,
  loadedValues,
  percent,
  placeOf,
  presenceWords,
  uncountedWords,
  valueLabel,
  sameSummary,
  selectSummary,
  selectionOf,
  serviceScope,
  servicesInfo,
  servicesWords,
  sharedWords,
  summarize,
  type NamedField,
} from './model';
import { fieldLevel, shortName } from '../../lib/fieldpath';

function row(id: string, patch: Partial<Row>, resource: [string, string][] = [['service.name', 'checkout']]): LoadedRow {
  return {
    row: { id, t: '1', t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [], ...patch },
    resource,
    scope: { name: 'lib', version: '', attributes: [] },
  };
}

describe('the loaded rows', () => {
  const rows = [
    row('a', { body: 'x', fields: [['attributes.http.route', '/pay'], ['attributes.tag', 'a'], ['attributes.tag', 'b']] }),
    row('b', { level: null, fields: [['attributes.http.route', '/cart']] }, [['service.name', 'cart'], ['host.name', 'n1']]),
    row('c', { trace_id: 'ab', fields: [] }),
  ];

  it('counts the rows that carry each field, most first, then by name', () => {
    expect(summarize(rows)).toEqual({
      n: 3,
      fields: [
        ['resource.attributes.service.name', 3],
        ['scope.name', 3],
        ['attributes.http.route', 2],
        ['level', 2],
        ['attributes.tag', 1],
        ['body', 1],
        ['resource.attributes.host.name', 1],
        ['trace_id', 1],
      ],
    });
  });

  it('computes the summary once per list of rows', () => {
    const s: LoadedRows = { key: 'k', rows, current: null, version: 1 };
    const a = selectSummary(s);
    expect(selectSummary({ ...s, current: 'a', version: 2 })).toBe(a);
    expect(sameSummary(a, summarize(rows.slice()))).toBe(true);
    expect(sameSummary(a, summarize(rows.slice(1)))).toBe(false);
  });

  it('distributes a field among the loaded rows, a row with several values under each', () => {
    expect(loadedValues(rows, 'attributes.tag')).toEqual({ n: 3, none: 2, values: [['a', 1], ['b', 1]] });
    expect(loadedValues(rows, 'resource.attributes.service.name')).toEqual({ n: 3, none: 0, values: [['checkout', 2], ['cart', 1]] });
    expect(loadedValues(rows, 'level')).toEqual({ n: 3, none: 1, values: [['info', 2]] });
  });
});

describe('all fields', () => {
  const named = (key: string, services: number): NamedField => ({ key, short: shortName(key), level: fieldLevel(key), services });
  const names = [
    named('attributes.http.route', 30),
    named('resource.attributes.service.name', 36),
    named('level', 36),
    named('body.msg', 12),
    named('scope.name', 20),
    named('attributes.user.id', 14),
  ];

  it('groups by level in a fixed order and keeps the given order inside each group', () => {
    const items = groupNames(names);
    expect(items.map((i) => (i.kind === 'group' ? `#${i.level}:${i.count}` : i.field.key))).toEqual([
      '#resource:1',
      'resource.attributes.service.name',
      '#scope:1',
      'scope.name',
      '#attribute:2',
      'attributes.http.route',
      'attributes.user.id',
      '#body:1',
      'body.msg',
      '#record:1',
      'level',
    ]);
  });

  it('keeps the heading of a collapsed group', () => {
    const items = groupNames(names, new Set(['attribute']));
    expect(items.filter((i) => i.kind === 'group' && i.level === 'attribute')).toEqual([{ kind: 'group', level: 'attribute', count: 2, collapsed: true }]);
    expect(items.some((i) => i.kind === 'field' && i.field.level === 'attribute')).toBe(false);
  });

  it('says which services choose the files', () => {
    const where: Condition[] = [
      { key: 'resource.attributes.service.name', op: 'in', values: ['checkout', 'cart'] },
      { key: 'resource.attributes.service.namespace', op: 'not_in', values: ['dev'] },
      { key: 'level', op: 'gte', value: 'warn' },
    ];
    expect(serviceScope(where)).toBe('service checkout, cart; namespace not dev');
    expect(serviceScope([{ key: 'level', op: 'gte', value: 'warn' }])).toBe(null);
  });

  it('says how many services carry a name', () => {
    expect(servicesWords(14, 120)).toBe('in 14 of 120 services');
    expect(servicesWords(1, 0)).toBe('in 1 service');
    expect(servicesWords(1, 1)).toBe('in the only service');
  });
});

describe('words', () => {
  it('rounds shares without claiming none or all', () => {
    expect(percent(0, 10)).toBe('0%');
    expect(percent(10, 10)).toBe('100%');
    expect(percent(1, 1000)).toBe('1%');
    expect(percent(999, 1000)).toBe('99%');
    expect(percent(1, 0)).toBe('–');
  });

  it('says what "35 of 36 services" means for the service name itself', () => {
    expect(servicesInfo('resource.attributes.service.name', 35, 36)).toEqual({
      short: '1 unnamed',
      long: 'one service sends records without a service name',
    });
    expect(servicesInfo('resource.attributes.service.name', 36, 36)).toEqual({ short: 'all', long: 'every one of the 36 services sends a name' });
    expect(servicesInfo('resource.attributes.service.name', 1, 1)).toEqual({ short: 'all', long: 'the only service sends a name' });
    expect(servicesInfo('attributes.http.route', 14, 36)).toEqual({ short: '14/36', long: 'in 14 of 36 services' });
  });

  it("says the field's own total as matching records only when it is the page's total", () => {
    const base = { carrying: 31_000, matches: 31_395, unknown: 0, ownFilter: false, done: true, pageTotal: 31_395, held: false };
    expect(presenceWords(base)).toBe('In 31,000 of 31,395 matching records (99%).');
    expect(presenceWords({ ...base, pageTotal: 31_394 })).toBe(
      'In 31,000 of 31,395 records (99%); counted later than the chart, which shows 31,394.',
    );
    expect(presenceWords({ ...base, pageTotal: 31_400 })).toBe(
      'In 31,000 of 31,395 records (99%); counted earlier than the chart, which shows 31,400.',
    );
    expect(presenceWords({ ...base, pageTotal: null })).toBe('In 31,000 of 31,395 matching records (99%).');
    expect(presenceWords({ ...base, done: false, pageTotal: 1 })).toBe('In 31,000 of 31,395 records counted so far (99%).');
    expect(presenceWords({ ...base, ownFilter: true, pageTotal: 5 })).toBe('In 31,000 of 31,395 records that match the other conditions (99%).');
    expect(presenceWords({ ...base, held: true, pageTotal: 40_000 })).toBe('In 31,000 of 31,395 matching records (99%).');
    // Records whose values were never counted are not counted as carrying the field (seen: user.id read
    // "In 59,268 of 94,438" while 36,171 of those were never counted).
    const user = { ...base, carrying: 23_097, matches: 94_438, unknown: 36_171, pageTotal: 94_438 };
    expect(presenceWords(user)).toBe('In at least 23,097 of 94,438 matching records (24%); for 36,171 of them it is not known.');
    expect(presenceWords({ ...user, pageTotal: 94_000 })).toBe(
      'In at least 23,097 of 94,438 records (24%); counted later than the chart, which shows 94,000; for 36,171 of them it is not known.',
    );
    // Held in live mode, the sentence carries the time of its counts.
    expect(presenceWords({ ...base, held: true, heldIn: 'from 14:02:10 to 14:03:10', pageTotal: 40_000 })).toBe('In 31,000 of 31,395 records that matched from 14:02:10 to 14:03:10 (99%).');
    expect(presenceWords({ ...user, carrying: 0, unknown: 33_206 })).toBe(
      'Too many different values to count. Search its values below, or see those of the loaded rows. At most 33,206 of the 94,438 matching records have it.',
    );
  });

  it("names level's values as the chart does", () => {
    expect([valueLabel('level', null), valueLabel('level', 'unknown'), valueLabel('level', 'warn')]).toEqual(['no severity', 'unknown severity', 'warn']);
    expect([valueLabel('attributes.a', null), valueLabel('attributes.a', ''), valueLabel('attributes.a', 'unknown')]).toEqual(['no value', '(empty)', 'unknown']);
  });

  it('says how many records could not be counted by value', () => {
    expect(uncountedWords(0, 10, 0)).toBeNull();
    expect(uncountedWords(36_171, 94_438, 0)).toBe(
      'Incomplete: 36,171 of 94,438 records could not be counted by value: the field has too many values in some files.',
    );
    expect(uncountedWords(2, 10, 5000)).toBe(
      'Incomplete: 2 of 10 records could not be counted by value: the field has too many values in some files (at least 5,000 distinct values).',
    );
  });

  it('says what else stop and continue act on', () => {
    const t = JSON.stringify(['t', 3600, 0, 'level']);
    const v = (k: string) => JSON.stringify(['v', k]);
    expect(sharedWords([t, v('a'), v('b'), v('c')], 'a')).toBe('also stops the chart and the counts of 2 other fields');
    expect(sharedWords([t, v('a')], 'a')).toBe('also stops the chart');
    expect(sharedWords([v('a')], 'a')).toBe(null);
  });
});

describe('where an opened field shows its values', () => {
  const where = (clicked?: 'loaded' | 'all') => ({
    pinned: new Set(['level']),
    loaded: new Set(['level', 'attributes.a']),
    all: new Set(['level', 'attributes.a', 'attributes.b']),
    clicked,
  });

  it('under its pin, else where it was opened, else the first list holding it, else under the pins', () => {
    expect(placeOf('level', where('all'))).toBe('pinned');
    expect(placeOf('attributes.a', where('all'))).toBe('all');
    expect(placeOf('attributes.a', where())).toBe('loaded');
    expect(placeOf('attributes.b', where('loaded'))).toBe('all');
    expect(placeOf('attributes.c', where())).toBe('opened');
    // All fields folded: the list does not hold it.
    expect(placeOf('attributes.b', { ...where('all'), all: null })).toBe('opened');
  });
});

describe('selection and filters', () => {
  const where: Condition[] = [
    { key: 'level', op: 'in', values: ['error', null] },
    { key: 'attributes.http.route', op: 'not_in', values: ['/health'] },
    { key: 'attributes.http.route', op: 'contains', value: 'pay' },
  ];

  it('marks included and excluded values, "no value" among them', () => {
    expect([...selectionOf(where, 'level')]).toEqual([
      ['error', 'included'],
      [null, 'included'],
    ]);
    expect([...selectionOf(where, 'attributes.http.route')]).toEqual([['/health', 'excluded']]);
    expect(selectionOf(where, 'body').size).toBe(0);
  });

  it('knows when counts leave out a condition on the field', () => {
    expect(hasConditionOn(where, 'attributes.http.route')).toBe(true);
    expect(hasConditionOn(where, 'body')).toBe(false);
  });

  it('filters values by text, "no value" by its words', () => {
    const values: [string | null, number][] = [['/pay', 3], ['/cart', 2], [null, 1]];
    expect(filterValues(values, 'PA')).toEqual([['/pay', 3]]);
    expect(filterValues(values, 'no val')).toEqual([[null, 1]]);
    expect(filterValues(values, ' ')).toEqual(values);
  });
});
