import { describe, expect, it } from 'vitest';
import type { Transport } from '../api/client';
import type { FieldsAnswer, FieldsRequest, Query } from '../api/wire';
import { FieldNamesStore, NAMES_LIMIT, fieldNamesRequest } from './fieldnames';

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

function setup() {
  const calls: { request: FieldsRequest; signal: AbortSignal; answer(a: FieldsAnswer): Promise<void> }[] = [];
  const transport = ((_op: string, request: FieldsRequest, signal: AbortSignal) =>
    new Promise((resolve) =>
      calls.push({
        request,
        signal,
        answer: async (a) => {
          resolve(a);
          await settle();
        },
      }),
    )) as unknown as Transport;
  return { store: new FieldNamesStore({ transport }), calls };
}

const Q = (over: Partial<Query> = {}): Query => ({ after: 1000, before: 2000, where: [], ...over });

const names = (...keys: string[]): FieldsAnswer => ({
  fields: keys.map((key, i) => ({ key, kinds: ['str'], class: 'low', services: 10 - i })),
  services: 10,
  matched: keys.length,
  truncated: false,
  status: { complete: true, covered: { after: 1000, before: 2000 }, settled_before: 0 },
});

describe('the field names of the range', () => {
  it('asks once, lazily, with no term, a high limit and only the service conditions', async () => {
    const { store, calls } = setup();
    store.setQuery(
      Q({
        tenant: 't',
        where: [
          { key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] },
          { key: 'resource.attributes.service.namespace', op: 'not_in', values: [null] },
          { key: 'resource.attributes.service.name', op: 'contains', value: 'x' },
          { key: 'level', op: 'gte', value: 'warn' },
        ],
      }),
    );
    expect(calls).toHaveLength(0);
    const release = store.need();
    store.need();
    expect(calls).toHaveLength(1);
    expect(calls[0]!.request).toEqual({
      op: 'fields',
      after: 1000,
      before: 2000,
      tenant: 't',
      limit: NAMES_LIMIT,
      where: [
        { key: 'resource.attributes.service.name', op: 'in', values: ['checkout'] },
        { key: 'resource.attributes.service.namespace', op: 'not_in', values: [null] },
      ],
    });
    release();
  });

  it('asks again only when the window, tenant or service conditions change', async () => {
    const { store, calls } = setup();
    store.need();
    store.setQuery(Q());
    store.setQuery(Q({ where: [{ key: 'level', op: 'gte', value: 'warn' }], text: { value: 'x', match: 'contains', scope: 'body' } }));
    expect(calls).toHaveLength(1);
    store.setQuery(Q({ before: 2100 }));
    expect(calls).toHaveLength(2);
    expect(calls[0]!.signal.aborted).toBe(true);
  });

  it('waits for a need after a change of range nobody needs', async () => {
    const { store, calls } = setup();
    const release = store.need();
    store.setQuery(Q());
    release();
    store.setQuery(Q({ before: 2100 }));
    expect(calls).toHaveLength(1);
    store.need();
    expect(calls).toHaveLength(2);
    expect(calls[1]!.request.before).toBe(2100);
  });

  it('searches locally: short name first, then path, then substrings', async () => {
    const { store, calls } = setup();
    store.need();
    store.setQuery(Q());
    await calls[0]!.answer(
      names('resource.attributes.k8s.pod.name', 'attributes.http.route', 'attributes.route', 'body.request.route_name', 'attributes.router', 'resource.attributes.service.name'),
    );
    const s = store.get();
    expect(s.state).toEqual({ kind: 'complete' });
    expect(s.names[0]).toMatchObject({ short: 'k8s.pod.name', level: 'resource' });
    expect(s.search('ROUTE').map((n) => n.key)).toEqual(['attributes.route', 'attributes.router', 'attributes.http.route', 'body.request.route_name']);
    expect(s.search('attributes.r').map((n) => n.key)).toEqual(['attributes.route', 'attributes.router']);
    expect(s.search('', 2)).toHaveLength(2);
    expect(s.search('nothing')).toEqual([]);
  });

  it('keeps the search fast for tens of thousands of names', async () => {
    const { store, calls } = setup();
    store.need();
    store.setQuery(Q());
    const many = Array.from({ length: 20_000 }, (_, i) => `attributes.app.config.k${i}`);
    await calls[0]!.answer(names(...many));
    const t = performance.now();
    for (let i = 0; i < 100; i++) store.get().search(`k${i}9`);
    // Generous: the bound guards against a quadratic search, not against a loaded machine.
    expect((performance.now() - t) / 100).toBeLessThan(100);
  });

  it('builds the request from the query alone', () => {
    expect(fieldNamesRequest(Q())).toEqual({ op: 'fields', after: 1000, before: 2000, limit: NAMES_LIMIT });
  });

  it('walks the parts of the plugin: the budget of a part is the normal walk, not an issue', async () => {
    const { store, calls } = setup();
    store.setQuery(Q());
    store.need();
    const first = names('a', 'b');
    await calls[0]!.answer({
      ...first,
      truncated: true,
      status: { complete: false, covered: { after: 1500, before: 2000 }, next: { v: 1 }, settled_before: 0, issues: [{ kind: 'budget', detail: 'the walk stopped at its budget' }] },
    });
    expect(calls).toHaveLength(2);
    expect(calls[1]!.request.next).toEqual({ v: 1 });
    await calls[1]!.answer(names('b', 'c'));
    const view = store.get();
    expect([view.state.kind, view.issues, view.names.map((n) => n.key), view.truncated]).toEqual(['complete', [], ['a', 'b', 'c'], true]);
  });
});
