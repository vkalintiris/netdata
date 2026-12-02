import { describe, expect, it } from 'vitest';
import type { Level, Row } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import { groupingNote, groupRows, PatternCache } from './group';

function lr(id: string, t: number, level: Level, service: string | null, body: string): LoadedRow {
  const row: Row = { id, t: String(t), t_source: 'record', resource: 0, scope: 0, level, body, fields: [] };
  return { row, resource: service === null ? [] : [['service.name', service]], scope: { name: '', version: '', attributes: [] } };
}

describe('groupRows', () => {
  it('groups by pattern with counts, shares, levels, services, example and times', () => {
    const rows = [
      lr('r1', 500, 'error', 'cart', 'connection refused to 10.0.0.1:5432'),
      lr('r2', 400, 'info', 'cart', 'GET /api/cart 200 in 4ms'),
      lr('r3', 300, 'warn', 'pay', 'connection refused to 10.0.0.2:5432'),
      lr('r4', 200, 'error', null, 'connection refused to 10.0.0.3:5432'),
      lr('r5', 100, 'info', 'pay', 'GET /api/cart 404 in 12ms'),
    ];
    const g = groupRows(rows);
    expect(g.total).toBe(5);
    expect(g.groups.map((x) => ({ ...x, example: x.example.row.id }))).toEqual([
      {
        pattern: 'connection refused to <ip>',
        count: 3,
        share: 0.6,
        levels: ['warn', 'error'],
        services: [
          ['cart', 1],
          ['pay', 1],
          [null, 1],
        ],
        example: 'r1',
        first: 200n,
        last: 500n,
        ids: ['r1', 'r3', 'r4'],
      },
      {
        pattern: 'GET /api/cart <num> in <num>ms',
        count: 2,
        share: 0.4,
        levels: ['info'],
        services: [
          ['cart', 1],
          ['pay', 1],
        ],
        example: 'r2',
        first: 100n,
        last: 400n,
        ids: ['r2', 'r5'],
      },
    ]);
  });

  it('orders ties by pattern text, whatever the order of the rows', () => {
    const a = [lr('1', 1, 'info', 'x', 'beta'), lr('2', 2, 'info', 'x', 'alpha')];
    expect(groupRows(a).groups.map((g) => g.pattern)).toEqual(['alpha', 'beta']);
    expect(groupRows([...a].reverse()).groups.map((g) => g.pattern)).toEqual(['alpha', 'beta']);
  });

  it('computes each row once and keeps the cache the size of what is loaded', () => {
    const cache = new PatternCache();
    const page1 = Array.from({ length: 100 }, (_, i) => lr(`a${i}`, i, 'info', 's', `item ${i}`));
    const page2 = Array.from({ length: 100 }, (_, i) => lr(`b${i}`, 100 + i, 'info', 's', `item ${i}`));
    groupRows(page1, cache);
    expect(cache.size).toBe(100);
    groupRows([...page1, ...page2], cache);
    expect(cache.size).toBe(200);
    // The far end let go: the cache follows.
    groupRows(page2.slice(0, 10), cache);
    expect(cache.size).toBe(10);
  });

  it('stays fast for 5,000 wide rows', () => {
    const attrs: [string, string][] = Array.from({ length: 300 }, (_, i) => [`attributes.app.config.k${i}`, `v${i % 7}`]);
    const msgs = ['GET /api/items/{n} 200 in {n}ms', 'retrying request to db-{n}.internal (attempt {n})', 'order o-3fa9c0b1d{n} placed by u-{n}'];
    const rows: LoadedRow[] = [];
    for (let i = 0; i < 5000; i++) {
      const row: Row = {
        id: `w${i}`,
        t: String(1_000_000 + i),
        t_source: 'record',
        resource: 0,
        scope: 0,
        level: 'info',
        body: msgs[i % 3]!.replaceAll('{n}', String(i)) + ' '.repeat(1 + (i % 5)) + 'x'.repeat(200),
        fields: attrs,
      };
      rows.push({ row, resource: [['service.name', `svc-${i % 40}`]], scope: { name: '', version: '', attributes: [] } });
    }
    const cache = new PatternCache();
    const t0 = performance.now();
    const g = groupRows(rows, cache);
    const cold = performance.now() - t0;
    const t1 = performance.now();
    groupRows(rows, cache);
    const warm = performance.now() - t1;
    expect(g.groups.length).toBe(3);
    // Bounds guard against a quadratic grouping, not against a loaded machine.
    expect(cold).toBeLessThan(500);
    expect(warm).toBeLessThan(100);
  });
});

describe('groupingNote', () => {
  const mapRow = (id: string, keys: string[]): LoadedRow => {
    const row: Row = { id, t: '1', t_source: 'record', resource: 0, scope: 0, level: 'info', fields: keys.map((k) => [`body.${k}`, 'x']) };
    return { row, resource: [], scope: { name: '', version: '', attributes: [] } };
  };

  it('says what the patterns group when more than half are shapes of fields or single lines', () => {
    const rows = [
      mapRow('m1', ['kind', 'did']),
      mapRow('m2', ['kind', 'did']),
      mapRow('m3', ['kind', 'commit']),
      lr('a', 5, 'info', 's', 'one post about the weather'),
      lr('b', 4, 'info', 's', 'another post with other words'),
      lr('c', 3, 'info', 's', 'GET /x 200'),
      lr('d', 2, 'info', 's', 'GET /x 404'),
    ];
    expect(groupingNote(groupRows(rows))).toBe(
      'These lines repeat few messages: 2 of the 5 patterns are the field names of records without a message (the shape of an event), and 2 more hold a single line.',
    );
  });

  it('says nothing when most patterns repeat a message, or when there are fewer than four', () => {
    const rows = [
      lr('a', 9, 'info', 's', 'GET /a 200'),
      lr('b', 8, 'info', 's', 'GET /a 404'),
      lr('c', 7, 'info', 's', 'refused 1'),
      lr('d', 6, 'info', 's', 'refused 2'),
      lr('e', 5, 'info', 's', 'timeout 1'),
      lr('f', 4, 'info', 's', 'timeout 2'),
      lr('g', 3, 'info', 's', 'a single line'),
      lr('h', 2, 'info', 's', 'another single'),
    ];
    expect(groupingNote(groupRows(rows))).toBeNull();
    expect(groupingNote(groupRows([lr('a', 1, 'info', 's', 'one'), lr('b', 2, 'info', 's', 'two words')]))).toBeNull();
  });
});
