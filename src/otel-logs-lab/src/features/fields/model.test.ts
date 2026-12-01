import { describe, expect, it } from 'vitest';
import type { Condition, Row } from '../../api/wire';
import { PINNED_DEFAULT } from '../../state/address';
import type { LoadedRow, LoadedRows } from '../../state/rows';
import {
  coverageWords,
  filterValues,
  groupNames,
  hasConditionOn,
  issueWords,
  leftWords,
  loadedValues,
  percent,
  pinsOf,
  rowPaths,
  sameSummary,
  selectSummary,
  selectionOf,
  serviceScope,
  servicesWords,
  sharedWords,
  summarize,
  togglePin,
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

  it('lists every path a row carries once, at its level', () => {
    expect([...rowPaths(rows[0]!)].sort()).toEqual(
      ['attributes.http.route', 'attributes.tag', 'body', 'level', 'resource.attributes.service.name', 'scope.name'].sort(),
    );
    // A record without a severity has no level.
    expect(rowPaths(rows[1]!).has('level')).toBe(false);
  });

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

describe('pins', () => {
  it('shows level and the service always, and the other defaults when the range has them', () => {
    const present = (p: string) => p === 'resource.attributes.host.name';
    expect(pinsOf(PINNED_DEFAULT, present)).toEqual({
      shown: ['level', 'resource.attributes.service.name', 'resource.attributes.host.name'],
      absent: [],
      isDefault: true,
    });
  });

  it("names the user's pins that the range does not have", () => {
    expect(pinsOf(['attributes.user.id', 'level'], () => false)).toEqual({ shown: ['level'], absent: ['attributes.user.id'], isDefault: false });
    expect(pinsOf([], () => true)).toEqual({ shown: [], absent: [], isDefault: false });
  });

  it('keeps only the shown defaults when the user pins a first field', () => {
    const shown = ['level', 'resource.attributes.service.name'];
    expect(togglePin(PINNED_DEFAULT, shown, 'attributes.http.route')).toEqual([...shown, 'attributes.http.route']);
    expect(togglePin(PINNED_DEFAULT, shown, 'level')).toEqual(PINNED_DEFAULT.filter((p) => p !== 'level'));
    expect(togglePin(['a'], shown, 'b')).toEqual(['a', 'b']);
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

  it('says the covered part in the unit of the window, as the chart does', () => {
    const now = 1_764_633_600;
    const w = { after: now - 90 * 86400, before: now };
    expect(coverageWords(w, { after: now - 12 * 86400, before: now })).toBe('counted the newest 12 of 90 days');
    expect(coverageWords(w, { after: now - 5 * 3600, before: now })).toBe('counted the newest 5 hours of 90 days');
    expect(coverageWords({ after: now - 6 * 3600, before: now }, { after: now - 3600, before: now })).toBe('counted the newest 1 of 6 hours');
    expect(coverageWords(w, null)).toBe('counted the newest 0 of 90 days');
    expect(coverageWords(w, { after: now - 86400, before: now }, 'listed the fields of')).toBe('listed the fields of the newest 1 of 90 days');
  });

  it('says how long is left', () => {
    expect(leftWords(40_000)).toBe('about 40 s left');
    expect(leftWords(180_000)).toBe('about 3 min left');
  });

  it("says a request's issues, leaving out another key's uncounted records", () => {
    expect(issueWords({ kind: 'source_failed', files: 2 }, 'k')).toBe('2 files could not be read');
    expect(issueWords({ kind: 'uncounted', key: 'other', records: 5, files: 1 }, 'k')).toBe(null);
    expect(issueWords({ kind: 'uncounted', key: 'k', records: 5, files: 1 }, 'k')).toBe(
      '5 records in 1 file could not be counted by value: the field has too many values there',
    );
    expect(issueWords({ kind: 'remote_unavailable', files: 1 }, null)).toBe('1 file is only in remote storage and was not read');
  });

  it('says what else stop and continue act on', () => {
    const t = JSON.stringify(['t', 3600, 0, 'level']);
    const v = (k: string) => JSON.stringify(['v', k]);
    expect(sharedWords([t, v('a'), v('b'), v('c')], 'a')).toBe('also stops the chart and the counts of 2 other fields');
    expect(sharedWords([t, v('a')], 'a')).toBe('also stops the chart');
    expect(sharedWords([v('a')], 'a')).toBe(null);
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
