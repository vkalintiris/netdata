import { describe, expect, it } from 'vitest';
import { decodeAddress, defaults } from '../../state/address';
import type { Pair, Resource, Row, Scope } from '../../api/wire';
import {
  aroundRequests,
  bodyTree,
  entriesOf,
  filterEntries,
  filterTree,
  flagsText,
  groupsOf,
  otlpOf,
  pickSource,
  recordLinkAddress,
  sourcesOf,
  traceLogs,
  type BodyNode,
} from './model';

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

describe('the source of "around this record"', () => {
  const svc = { key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] };
  const cases: Record<string, { resource: Resource; keys: string[]; label: string; where: unknown[] }> = {
    'pod first, with the service': {
      resource: [
        ['host.name', 'n01'],
        ['service.name', 'checkout'],
        ['service.instance.id', 'i-1'],
        ['container.id', 'c0ffee'],
        ['k8s.pod.name', 'checkout-7f9'],
      ],
      keys: ['k8s.pod.name', 'container.id', 'service.instance.id', 'host.name', 'service'],
      label: 'same pod: checkout-7f9',
      where: [svc, { key: 'resource.attributes.k8s.pod.name', op: 'in', values: ['checkout-7f9'] }],
    },
    'container when there is no pod': {
      resource: [
        ['service.name', 'checkout'],
        ['container.id', 'c0ffee'],
        ['host.name', 'n01'],
      ],
      keys: ['container.id', 'host.name', 'service'],
      label: 'same container: c0ffee',
      where: [svc, { key: 'resource.attributes.container.id', op: 'in', values: ['c0ffee'] }],
    },
    'host only': {
      resource: [
        ['service.name', 'checkout'],
        ['host.name', 'n01'],
      ],
      keys: ['host.name', 'service'],
      label: 'same host: n01',
      where: [svc, { key: 'resource.attributes.host.name', op: 'in', values: ['n01'] }],
    },
    'the service alone': {
      resource: [['service.name', 'checkout']],
      keys: ['service'],
      label: 'same service: checkout',
      where: [svc],
    },
    'no service name is a stream of its own': {
      resource: [['host.name', 'n01']],
      keys: ['host.name', 'service'],
      label: 'same host: n01',
      where: [
        { key: 'resource.attributes.service.name', op: 'in', values: [null] },
        { key: 'resource.attributes.host.name', op: 'in', values: ['n01'] },
      ],
    },
  };
  for (const [name, c] of Object.entries(cases))
    it(name, () => {
      const sources = sourcesOf(c.resource);
      expect(sources.map((s) => s.key)).toEqual(c.keys);
      expect({ label: sources[0]!.label, where: sources[0]!.where }).toEqual({ label: c.label, where: c.where });
    });

  it('takes the source the address names, else the default', () => {
    const sources = sourcesOf(cases['pod first, with the service']!.resource);
    expect(pickSource(sources, 'host.name').key).toBe('host.name');
    expect(pickSource(sources, 'service').label).toBe('same service: checkout');
    expect(pickSource(sources, 'bogus').key).toBe('k8s.pod.name');
    expect(pickSource(sources, null).key).toBe('k8s.pod.name');
  });

  it('asks a day on each side of the record, anchored at it in both directions', () => {
    const where = sourcesOf([['service.name', 'a']])[0]!.where;
    expect(aroundRequests(row(), where, { older: 1, newer: 2 }, 50)).toEqual({
      older: { op: 'rows', query: { after: T_S - 86400, before: T_S + 1, where }, limit: 50, direction: 'backward', anchor: { id: 'r1' } },
      newer: { op: 'rows', query: { after: T_S, before: T_S + 2 * 86400 + 1, where }, limit: 50, direction: 'forward', anchor: { id: 'r1' } },
    });
  });
});

describe('the logs of the trace and the link', () => {
  it('sets a trace id condition and an hour on each side', () => {
    expect(traceLogs(row({ trace_id: 'abc' }))).toEqual({ where: [{ key: 'trace_id', op: 'in', values: ['abc'] }], window: { after: T_S - 3600, before: T_S + 3601 } });
    expect(traceLogs(row())).toBeNull();
  });

  it('links with an absolute range and the list anchored at the record', () => {
    const a = { ...defaults(), range: { kind: 'relative' as const, seconds: 900 } };
    const inside = recordLinkAddress(a, (T_S + 10) * 1000, row());
    expect({ range: inside.range, rec: inside.rec, anchor: inside.anchor }).toEqual({
      range: { kind: 'absolute', after: T_S + 11 - 900, before: T_S + 11 },
      rec: 'r1',
      anchor: 'r1',
    });
    // A record outside the page's window brings its own range.
    const outside = recordLinkAddress(decodeAddress('?range=100-200').address, 0, row());
    expect(outside.range).toEqual({ kind: 'absolute', after: T_S - 3600, before: T_S + 3601 });
  });
});

describe('the OTLP JSON', () => {
  it('is one LogRecord with its resource and scope, values as strings', () => {
    const r = row({
      severity_text: 'ERROR',
      severity_number: 17,
      observed: '1796020496200000000',
      event_name: 'payment.failed',
      trace_id: '0af7651916cd43dd8448eb211c80319c',
      span_id: 'b7ad6b7169203331',
      flags: 1,
      fields: [
        ['body.msg', 'paid'],
        ['body.user.name', 'ana'],
        ['body.tags', 'a'],
        ['body.tags', 'b'],
        ['attributes.http.status_code', '500'],
      ],
    });
    const resource: Resource = [['service.name', 'checkout']];
    const scope: Scope = { name: 'io.app', version: '1.2', attributes: [] };
    expect(otlpOf(r, resource, scope)).toEqual({
      resourceLogs: [
        {
          resource: { attributes: [{ key: 'service.name', value: { stringValue: 'checkout' } }] },
          scopeLogs: [
            {
              scope: { name: 'io.app', version: '1.2' },
              logRecords: [
                {
                  timeUnixNano: T,
                  observedTimeUnixNano: '1796020496200000000',
                  severityNumber: 17,
                  severityText: 'ERROR',
                  eventName: 'payment.failed',
                  body: {
                    kvlistValue: {
                      values: [
                        { key: 'msg', value: { stringValue: 'paid' } },
                        { key: 'user', value: { kvlistValue: { values: [{ key: 'name', value: { stringValue: 'ana' } }] } } },
                        { key: 'tags', value: { arrayValue: { values: [{ stringValue: 'a' }, { stringValue: 'b' }] } } },
                      ],
                    },
                  },
                  attributes: [{ key: 'http.status_code', value: { stringValue: '500' } }],
                  flags: 1,
                  traceId: '0af7651916cd43dd8448eb211c80319c',
                  spanId: 'b7ad6b7169203331',
                },
              ],
            },
          ],
        },
      ],
    });
  });

  it('leaves out a record time that was not sent, and keeps a text body as text', () => {
    const out = otlpOf(row({ t_source: 'observed', body: 'hello', level: null }), [], { name: '', version: '', attributes: [] }) as {
      resourceLogs: { scopeLogs: { scope: unknown; logRecords: unknown[] }[] }[];
    };
    expect(out.resourceLogs[0]!.scopeLogs[0]).toEqual({ scope: {}, logRecords: [{ observedTimeUnixNano: T, body: { stringValue: 'hello' } }] });
  });

  it('writes a body node with a value and children as dotted keys beside it', () => {
    const out = otlpOf(row({ fields: [['body.a', '1'], ['body.a.b', '2']] }), [], { name: '', version: '', attributes: [] }) as {
      resourceLogs: { scopeLogs: { logRecords: { body: unknown }[] }[] }[];
    };
    expect(out.resourceLogs[0]!.scopeLogs[0]!.logRecords[0]!.body).toEqual({
      kvlistValue: { values: [{ key: 'a', value: { stringValue: '1' } }, { key: 'a.b', value: { stringValue: '2' } }] },
    });
  });
});

it('says what the trace flags mean', () => {
  expect([flagsText(1), flagsText(0), flagsText(0x101)]).toEqual(['0x01 sampled', '0x00 not sampled', '0x01 sampled']);
});
