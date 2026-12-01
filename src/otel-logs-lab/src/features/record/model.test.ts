import { describe, expect, it } from 'vitest';
import { decodeAddress, defaults } from '../../state/address';
import type { Pair, Resource, Row, Scope } from '../../api/wire';
import { bodyTree, entriesOf, filterEntries, filterTree, flagsText, groupsOf, levelSourceWords, recordLinkAddress, timeSourceWords, type BodyNode } from './model';

const T = '1796020496123456789';
const T_S = 1796020496;

function row(patch: Partial<Row> = {}): Row {
  return { id: 'r1', t: T, t_source: 'record', resource: 0, scope: 0, level: 'error', fields: [], ...patch };
}

const leaf = (name: string, path: string, values: string[], cut: number[] = []): BodyNode => ({ name, path, values, cut, children: [] });

describe('the body tree', () => {
  it('nests dotted paths, keeps stored order, and keeps several values of one field', () => {
    const pairs: Pair[] = [
      ['body.msg', 'paid'],
      ['body.user.name', 'ana'],
      ['body.tags', 'a'],
      ['body.user.id', 'u7'],
      ['body.tags', 'b'],
      ['attributes.x', 'not body'],
    ];
    expect(bodyTree(pairs, new Map([['body.msg', [40000]]]))).toEqual([
      leaf('msg', 'body.msg', ['paid'], [40000]),
      { name: 'user', path: 'body.user', values: [], cut: [], children: [leaf('name', 'body.user.name', ['ana']), leaf('id', 'body.user.id', ['u7'])] },
      leaf('tags', 'body.tags', ['a', 'b']),
    ]);
  });

  it('keeps a node that has both a value and children', () => {
    expect(bodyTree([['body.a', '1'], ['body.a.b', '2']])).toEqual([{ name: 'a', path: 'body.a', values: ['1'], cut: [], children: [leaf('b', 'body.a.b', ['2'])] }]);
  });

  it('filters by name or value, keeping the ancestors of a match', () => {
    const tree = bodyTree([
      ['body.msg', 'paid'],
      ['body.user.name', 'ana'],
      ['body.user.id', 'u7'],
    ]);
    expect(filterTree(tree, 'ANA')).toEqual([{ name: 'user', path: 'body.user', values: [], cut: [], children: [leaf('name', 'body.user.name', ['ana'])] }]);
    // A matching inner node keeps its whole subtree.
    expect(filterTree(tree, 'user')).toEqual([tree[1]]);
    expect(filterTree(tree, '')).toEqual(tree);
  });
});

describe('the groups and the filter', () => {
  it('groups by level, one entry per field, sorted by short name except the body', () => {
    const r = row({
      fields: [
        ['attributes.zeta', 'z'],
        ['body.b', '1'],
        ['attributes.Alpha', 'a'],
        ['attributes.alpha', 'x'],
        ['attributes.alpha', 'y'],
        ['body.a', '2'],
      ],
      cut: [['attributes.zeta', 50000]],
    });
    const resource: Resource = [
      ['service.name', 'checkout'],
      ['host.name', 'n01'],
    ];
    const scope: Scope = { name: 'io.app', version: '', attributes: [['logger.kind', 'slf4j']] };
    expect(groupsOf(r, resource, scope)).toEqual([
      { id: 'body', title: 'Body', entries: [{ path: 'body.b', values: ['1'], cut: [] }, { path: 'body.a', values: ['2'], cut: [] }] },
      {
        id: 'attributes',
        title: 'Attributes',
        entries: [
          { path: 'attributes.Alpha', values: ['a'], cut: [] },
          { path: 'attributes.alpha', values: ['x', 'y'], cut: [] },
          { path: 'attributes.zeta', values: ['z'], cut: [50000] },
        ],
      },
      { id: 'scope', title: 'Scope', entries: [{ path: 'scope.name', values: ['io.app'], cut: [] }, { path: 'scope.attributes.logger.kind', values: ['slf4j'], cut: [] }] },
      {
        id: 'resource',
        title: 'Resource',
        entries: [
          { path: 'resource.attributes.host.name', values: ['n01'], cut: [] },
          { path: 'resource.attributes.service.name', values: ['checkout'], cut: [] },
        ],
      },
    ]);
  });

  it('filters entries by full path, short name or any value, ignoring case', () => {
    const entries = entriesOf(
      [
        ['resource.attributes.service.name', 'checkout'],
        ['resource.attributes.host.name', 'n01'],
        ['resource.attributes.k8s.pod.name', 'cart-1'],
      ],
      new Map(),
      false,
    );
    const paths = (term: string) => filterEntries(entries, term).map((e) => e.path);
    expect(paths('CHECK')).toEqual(['resource.attributes.service.name']);
    expect(paths('resource.attributes.host')).toEqual(['resource.attributes.host.name']);
    expect(paths('pod.name')).toEqual(['resource.attributes.k8s.pod.name']);
    expect(paths('name')).toHaveLength(3);
    expect(paths('  ')).toHaveLength(3);
    expect(paths('nothing')).toEqual([]);
  });
});

describe('the facts and the link', () => {
  it('says where the time and the level come from', () => {
    expect([timeSourceWords('record'), timeSourceWords('observed')]).toEqual(['record time', 'observed time: the record has no time of its own']);
    expect([
      levelSourceWords(row({ severity_number: '17', severity_text: 'ERROR' })),
      levelSourceWords(row({ severity_text: 'Warning' })),
      levelSourceWords(row({ severity_number: '99', severity_text: 'loud' })),
      levelSourceWords(row({ level: null })),
    ]).toEqual(['from the severity number 17', 'from the severity text “Warning”', 'the severity sent is not one of the known levels', 'no severity was sent']);
  });

  it('links with an absolute range and the list anchored at the record\'s time', () => {
    const a = { ...defaults(), range: { kind: 'relative' as const, seconds: 900 } };
    const inside = recordLinkAddress(a, (T_S + 10) * 1000, row());
    expect({ range: inside.range, rec: inside.rec, anchor: inside.anchor }).toEqual({
      range: { kind: 'absolute', after: T_S + 11 - 900, before: T_S + 11 },
      rec: 'r1',
      anchor: `t:${T}`,
    });
    // A record outside the page's window brings its own range.
    const outside = recordLinkAddress(decodeAddress('?range=100-200').address, 0, row());
    expect(outside.range).toEqual({ kind: 'absolute', after: T_S - 3600, before: T_S + 3601 });
  });
});

it('says what the trace flags mean', () => {
  expect([flagsText(1), flagsText(0), flagsText(0x101)]).toEqual(['0x01 sampled', '0x00 not sampled', '0x01 sampled']);
});
