import { describe, expect, it } from 'vitest';
import type { Resource, Row } from '../../api/wire';
import { aroundParam } from '../../state/actions';
import { aroundRequests, aroundTitle, parseAround, pickSource, sourcesOf, stepSource } from './around';

const T = '1796020496123456789';
const T_S = 1796020496;

function row(patch: Partial<Row> = {}): Row {
  return { id: 'r1', t: T, t_source: 'record', resource: 0, scope: 0, level: 'error', fields: [], ...patch };
}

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
      label: 'pod checkout-7f9',
      where: [svc, { key: 'resource.attributes.k8s.pod.name', op: 'in', values: ['checkout-7f9'] }],
    },
    'container when there is no pod': {
      resource: [
        ['service.name', 'checkout'],
        ['container.id', 'c0ffee'],
        ['host.name', 'n01'],
      ],
      keys: ['container.id', 'host.name', 'service'],
      label: 'container c0ffee',
      where: [svc, { key: 'resource.attributes.container.id', op: 'in', values: ['c0ffee'] }],
    },
    'host only': {
      resource: [
        ['service.name', 'checkout'],
        ['host.name', 'n01'],
      ],
      keys: ['host.name', 'service'],
      label: 'host n01',
      where: [svc, { key: 'resource.attributes.host.name', op: 'in', values: ['n01'] }],
    },
    'the service alone': {
      resource: [['service.name', 'checkout']],
      keys: ['service'],
      label: 'service checkout',
      where: [svc],
    },
    'no service name is a stream of its own': {
      resource: [['host.name', 'n01']],
      keys: ['host.name', 'service'],
      label: 'host n01',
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
    expect(pickSource(sources, 'service').label).toBe('service checkout');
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


describe('the address and the words of the view', () => {
  it('holds the source and the record the view is around; the id may hold colons', () => {
    const cases: Record<string, { value: string | null; rec: string | null; want: ReturnType<typeof parseAround> }> = {
      'source and centre': { value: 'k8s.pod.name:1796:a:3', rec: 'other', want: { source: 'k8s.pod.name', centre: '1796:a:3' } },
      'the older form, around the open record': { value: 'host.name', rec: 'r9', want: { source: 'host.name', centre: 'r9' } },
      'nothing to centre on': { value: 'host.name', rec: null, want: null },
      'no around: the open record, default source': { value: null, rec: 'r9', want: { source: null, centre: 'r9' } },
      'an empty id falls back to the open record': { value: 'service:', rec: 'r9', want: { source: 'service', centre: 'r9' } },
    };
    for (const [name, c] of Object.entries(cases)) expect(parseAround(c.value, c.rec), name).toEqual(c.want);
    expect(parseAround(aroundParam('service', 'a:b'), null)).toEqual({ source: 'service', centre: 'a:b' });
  });

  it('says what the view shows, whatever the filters', () => {
    const pod = sourcesOf([['service.name', 'checkout'], ['k8s.pod.name', 'checkout-7d9f']])[0]!;
    // At the precision of the centre's line: milliseconds, or nanoseconds where a neighbour shares the millisecond.
    expect(aroundTitle(pod, row({ t: '1764484496123456789' }), 'utc')).toBe('Lines of pod checkout-7d9f around 2025-11-30 06:34:56.123 UTC, whatever the filters');
    expect(aroundTitle(pod, row({ t: '1764484496123456789' }), 'utc', 'ns')).toBe(
      'Lines of pod checkout-7d9f around 2025-11-30 06:34:56.123456789 UTC, whatever the filters',
    );
    const none = sourcesOf([])[0]!;
    expect(aroundTitle(none, row(), 'utc')).toMatch(/^Lines without a service name around /);
  });

  it('steps narrower and wider in the fixed order', () => {
    const sources = sourcesOf([['service.name', 's'], ['host.name', 'h'], ['k8s.pod.name', 'p']]);
    expect(stepSource(sources, sources[0]!, 1)?.key).toBe('host.name');
    expect(stepSource(sources, sources[0]!, -1)).toBeNull();
    expect(stepSource(sources, sources[2]!, 1)).toBeNull();
  });
});
