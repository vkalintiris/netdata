import { describe, expect, it } from 'vitest';
import { rowOf, rowStarts } from './BigText';
import { ancestorsOf, filterJson, initiallyOpen, innerWords, JSON_FIRST, looksLikeJson, parseJsonBody } from './json';
import { findMatches, matchWords, segmentsOf, type Target } from './search';

const T = (key: string, text: string, alt?: string): Target => ({ key, text, group: 'g', entry: 0, ...(alt !== undefined ? { alt } : {}) });

describe('search within a record', () => {
  it('finds every occurrence in order, ignoring case, and a full-path hit once', () => {
    const found = findMatches([T('n:attributes.http.method', 'method', 'attributes.http.method'), T('v:a:0', 'GET get Get'), T('n:resource.attributes.host.name', 'name', 'resource.attributes.host.name')], 'get');
    expect(found.matches).toEqual([
      { key: 'v:a:0', offset: 0 },
      { key: 'v:a:0', offset: 4 },
      { key: 'v:a:0', offset: 8 },
    ]);
    const byPath = findMatches([T('n:resource.attributes.host.name', 'name', 'resource.attributes.host.name')], 'host');
    expect(byPath.matches).toEqual([{ key: 'n:resource.attributes.host.name', offset: -1 }]);
    expect(findMatches([T('x', 'abc')], '  ').matches).toEqual([]);
  });

  it('caps the matches of a megabyte value and says so', () => {
    const big = 'ab'.repeat(750_000);
    const t0 = performance.now();
    const found = findMatches([T('v:body:0', big)], 'b', 10_000);
    expect(performance.now() - t0).toBeLessThan(1000);
    expect({ n: found.matches.length, capped: found.capped }).toEqual({ n: 10_000, capped: true });
    expect(matchWords(found, 0)).toBe('1 of 10,000+ matches');
    expect(matchWords(findMatches([T('x', 'abc')], 'b'), 0)).toBe('1 of 1 match');
    expect(matchWords(findMatches([T('x', 'abc')], 'z'), 0)).toBe('no match');
  });

  it('cuts a part of a text into plain and marked segments, the current one apart', () => {
    expect(segmentsOf('one two one', 0, 11, [0, 8], 3, 8)).toEqual([
      { text: 'one', mark: 'match' },
      { text: ' two ', mark: 'none' },
      { text: 'one', mark: 'current' },
    ]);
    // A match that starts before the part shows its end.
    expect(segmentsOf('abcdef', 2, 6, [1], 3, null)).toEqual([
      { text: 'cd', mark: 'match' },
      { text: 'ef', mark: 'none' },
    ]);
  });
});

describe('a JSON body as a tree', () => {
  it('parses objects and arrays only, with paths that hold their ancestors', () => {
    expect(looksLikeJson('  {"a":1}')).toBe(true);
    expect(looksLikeJson('hello {')).toBe(false);
    expect(parseJsonBody('"text"')).toBeNull();
    expect(parseJsonBody('{"a": [1, {"b/c": null}], "s": "x"')).toBeNull();
    const root = parseJsonBody('{"a": [1, {"b/c": null}], "s": "x", "t": true}')!;
    const a = root.children[0]!;
    expect({ key: a.key, kind: a.kind, words: innerWords(a) }).toEqual({ key: 'a', kind: 'array', words: '[2 items]' });
    expect(a.children[1]!.children[0]).toEqual({ key: 'b/c', path: '/a/1/b~1c', kind: 'null', value: 'null', children: [] });
    expect(root.children.map((n) => [n.key, n.kind, n.value])).toEqual([
      ['a', 'array', ''],
      ['s', 'string', 'x'],
      ['t', 'boolean', 'true'],
    ]);
    expect(ancestorsOf('/a/1/b~1c')).toEqual(['/a', '/a/1']);
  });

  it('opens only what fits the budget at first', () => {
    const wide = JSON.stringify({ items: Array.from({ length: 5000 }, (_, i) => ({ id: i, tags: ['x', 'y'] })), meta: { n: 1 } });
    const root = parseJsonBody(wide)!;
    const open = initiallyOpen(root, 200);
    expect(open.has('/items')).toBe(true);
    expect(open.has('/meta')).toBe(true);
    // 100 items drawn under /items, then items opened breadth first while the budget lasts.
    expect(open.has('/items/0')).toBe(true);
    expect(open.has('/items/99')).toBe(false);
    let drawn = root.children.length;
    for (const p of open) {
      let n = root;
      for (const k of p.split('/').slice(1)) n = n.children.find((c) => c.key === k)!;
      drawn += Math.min(n.children.length, JSON_FIRST);
    }
    expect(drawn).toBeLessThanOrEqual(200);
  });

  it('filters by key or value, keeping the parents of a match', () => {
    const root = parseJsonBody('{"user": {"name": "ana", "id": 7}, "msg": "paid"}')!;
    const f = filterJson(root.children, 'ANA');
    expect(f.map((n) => [n.key, n.children.map((c) => c.key)])).toEqual([['user', ['name']]]);
  });
});

describe('a text of megabytes in rows', () => {
  it('breaks at lines and every 200 characters of a long line', () => {
    const text = `a\n${'x'.repeat(450)}\nb`;
    const starts = rowStarts(text, 200);
    expect(starts).toEqual([0, 2, 202, 402, 453]);
    expect(rowOf(starts, 300)).toBe(2);
    expect(rowOf(starts, 0)).toBe(0);
    expect(rowOf(starts, text.length - 1)).toBe(4);
  });
});
