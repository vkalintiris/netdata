import { describe, expect, it } from 'vitest';
import type { Row } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import { formatAnchor, parseAnchor, wireAnchor } from './anchor';
import { messageOf, pairsOf, rowText, valuesOrNone as valuesAt } from '../../lib/row';
import { highlightOf, pairsWithin, segments } from './text';
import { RowWindow } from './window';

const row = (over: Partial<Row> = {}): Row => ({
  id: 'r1',
  t: '1764633599123456789',
  t_source: 'record',
  resource: 0,
  scope: 0,
  level: 'error',
  fields: [],
  ...over,
});

const loaded = (over: Partial<Row> = {}): LoadedRow => ({
  row: row(over),
  resource: [
    ['service.name', 'checkout'],
    ['host.name', 'n12'],
  ],
  scope: { name: 'lib', version: '', attributes: [['a', '1']] },
});

describe('the pairs of a record without a text message', () => {
  it('are the body leaves in stored order, then the attributes', () => {
    const r = row({
      fields: [
        ['attributes.http.route', '/pay'],
        ['body.user.name', 'x'],
        ['attributes.k', 'v'],
        ['body.a', '1'],
      ],
    });
    expect(messageOf(r)).toBeNull();
    expect(pairsOf(r)).toEqual([
      ['body.user.name', 'x'],
      ['body.a', '1'],
      ['attributes.http.route', '/pay'],
      ['attributes.k', 'v'],
    ]);
  });

  it('a text body is the message, an empty one is not', () => {
    expect(messageOf(row({ body: 'payment failed' }))).toBe('payment failed');
    expect(messageOf(row({ body: '' }))).toBeNull();
  });

  const cases: Record<string, { budget: number; shown: number; more: number }> = {
    'all fit': { budget: 100, shown: 3, more: 0 },
    'two fit': { budget: 12, shown: 2, more: 1 },
    'the first always shows': { budget: 1, shown: 1, more: 2 },
  };
  for (const [name, c] of Object.entries(cases))
    it(`as many as fit: ${name}`, () => {
      // Each is "x=yyy " with its short name: 6 characters.
      const pairs: [string, string][] = [
        ['attributes.a', 'aaa'],
        ['attributes.b', 'bbb'],
        ['body.c', 'ccc'],
      ];
      const r = pairsWithin(pairs, c.budget);
      expect({ shown: r.shown.length, more: r.more }).toEqual({ shown: c.shown, more: c.more });
    });
});

describe('the values of a path', () => {
  const lr = loaded({
    body: 'hello',
    trace_id: 'abc',
    fields: [
      ['attributes.tag', 'a'],
      ['attributes.tag', 'b'],
    ],
  });
  const cases: Record<string, { path: string; want: (string | null)[] }> = {
    level: { path: 'level', want: ['error'] },
    'a resource attribute': { path: 'resource.attributes.host.name', want: ['n12'] },
    'several values': { path: 'attributes.tag', want: ['a', 'b'] },
    'no value': { path: 'attributes.none', want: [null] },
    'per-row column': { path: 'trace_id', want: ['abc'] },
    'an empty scope version is no value': { path: 'scope.version', want: [null] },
    'a scope attribute': { path: 'scope.attributes.a', want: ['1'] },
    body: { path: 'body', want: ['hello'] },
  };
  for (const [name, c] of Object.entries(cases)) it(name, () => expect(valuesAt(lr, c.path)).toEqual(c.want));
});

describe('the free text is highlighted', () => {
  const cases: Record<string, { value: string; text: Parameters<typeof highlightOf>[0]; want: [string, boolean][] }> = {
    'contains, any case, every occurrence': {
      value: 'Timeout after timeout',
      text: { value: 'TIMEOUT', match: 'contains', scope: 'body' },
      want: [
        ['Timeout', true],
        [' after ', false],
        ['timeout', true],
      ],
    },
    'equals, the whole value': { value: 'abc', text: { value: 'abc', match: 'equals', scope: 'all' }, want: [['abc', true]] },
    'equals, not a part': { value: 'abcd', text: { value: 'abc', match: 'equals', scope: 'all' }, want: [['abcd', false]] },
    'no text': { value: 'abc', text: undefined, want: [['abc', false]] },
  };
  for (const [name, c] of Object.entries(cases))
    it(name, () => expect(segments(c.value, highlightOf(c.text)).map((s) => [s.text, s.mark])).toEqual(c.want));
});

describe('a copied row', () => {
  it('as a line: time with nanoseconds, level, service, the whole message', () => {
    const long = 'x'.repeat(5000);
    expect(rowText(loaded({ body: long }), 'utc', { view: 'lines' })).toBe(`2025-12-01 23:59:59.123456789 UTC error checkout ${long}`);
  });
  it('as a line of pairs when there is no text message', () => {
    const lr = loaded({ fields: [['attributes.k', 'v'], ['body.m', 'hi']] });
    expect(rowText(lr, 'utc', { view: 'lines' })).toBe('2025-12-01 23:59:59.123456789 UTC error checkout m=hi k=v');
  });
  it('as a table row: the shown columns, tab-separated, several values joined', () => {
    const lr = loaded({ fields: [['attributes.tag', 'a'], ['attributes.tag', 'b']] });
    expect(rowText(lr, 'utc', { view: 'table', cols: ['level', 'attributes.tag', 'attributes.none'] })).toBe(
      '2025-12-01 23:59:59.123456789 UTC\terror\ta, b\t',
    );
  });
});

describe('the anchor', () => {
  const cases: Record<string, { text: string | null; start: ReturnType<typeof parseAnchor>; wire: unknown }> = {
    none: { text: null, start: { kind: 'end' }, wire: undefined },
    instant: { text: 't:1764633599123456789', start: { kind: 'time', ns: '1764633599123456789' }, wire: { time: '1764633599123456789' } },
    row: { text: '1764.3.0', start: { kind: 'id', id: '1764.3.0' }, wire: { id: '1764.3.0' } },
    'a bad instant': { text: 't:soon', start: null, wire: undefined },
  };
  for (const [name, c] of Object.entries(cases))
    it(name, () => {
      const start = parseAnchor(c.text);
      expect(start).toEqual(c.start);
      if (start) {
        expect(wireAnchor(start)).toEqual(c.wire);
        expect(formatAnchor(start)).toBe(c.text);
      }
    });
});

describe('the rows held', () => {
  const lr = (id: string): LoadedRow => ({ ...loaded(), row: row({ id }) });
  const ids = (w: RowWindow) => w.rows.map((r) => r.row.id);

  it('adds by identity at either end, in page order', () => {
    const w = new RowWindow(10);
    w.add('bottom', [lr('c'), lr('d')]);
    // The top's walk goes away from the list: its first row lands just above the top.
    w.add('top', [lr('b'), lr('a'), lr('c')]);
    expect(ids(w)).toEqual(['a', 'b', 'c', 'd']);
    expect(w.indexOf('c')).toBe(2);
  });

  it('lets go of the far end past the bound, and forgets those ids', () => {
    const w = new RowWindow(3);
    w.add('bottom', [lr('a'), lr('b'), lr('c')]);
    w.reachEnd('top');
    expect(w.add('bottom', [lr('d'), lr('e')])).toEqual({ added: 2, dropped: 2 });
    expect(ids(w)).toEqual(['c', 'd', 'e']);
    expect({ ends: w.ends, trimmed: w.trimmed }).toEqual({ ends: { top: false, bottom: false }, trimmed: { top: true, bottom: false } });
    expect(w.has('a')).toBe(false);
    w.add('top', [lr('b')]);
    expect(ids(w)).toEqual(['b', 'c', 'd']);
    expect(w.trimmed.bottom).toBe(true);
  });
  describe('merging rows at their place by time', () => {
    // Rows at whole seconds; `id` names the second and a letter.
    const at = (sec: number, id: string): LoadedRow => ({ ...loaded(), row: row({ id, t: `${sec}000000000` }) });
    const held = () => {
      const w = new RowWindow(6);
      // Newest first: 50, 40, 30.
      w.add('bottom', [at(50, '50'), at(40, '40'), at(30, '30')]);
      w.reachEnd('top');
      return w;
    };
    const cases: Record<string, { rows: LoadedRow[]; want: string[]; added: number }> = {
      'a late row goes to its place, not to the top': { rows: [at(45, '45')], want: ['50', '45', '40', '30'], added: 1 },
      'newer rows at the head': { rows: [at(55, '55'), at(60, '60')], want: ['60', '55', '50', '40', '30'], added: 2 },
      'at an instant held, after the held rows of it (it came later)': { rows: [at(40, '40b')], want: ['50', '40b', '40', '30'], added: 1 },
      'two of one instant keep the order they came in': { rows: [at(45, '45a'), at(45, '45b')], want: ['50', '45b', '45a', '40', '30'], added: 2 },
      'older than everything held: outside, not added': { rows: [at(20, '20')], want: ['50', '40', '30'], added: 0 },
      'held ids are dropped': { rows: [at(40, '40'), at(42, '42'), at(42, '42')], want: ['50', '42', '40', '30'], added: 1 },
    };
    for (const [name, c] of Object.entries(cases))
      it(name, () => {
        const w = held();
        expect(w.merge(c.rows, true, 'bottom').added).toBe(c.added);
        expect(ids(w)).toEqual(c.want);
      });

    it('newer than a head that was let go: outside, not added', () => {
      const w = held();
      w.ends.top = false;
      w.trimmed.top = true;
      expect(w.merge([at(60, '60'), at(45, '45')], true, 'bottom').added).toBe(1);
      expect(ids(w)).toEqual(['50', '45', '40', '30']);
    });

    it('oldest first, by the same rule', () => {
      const w = new RowWindow(6);
      w.add('bottom', [at(30, '30'), at(40, '40'), at(50, '50')]);
      w.reachEnd('bottom');
      w.merge([at(45, '45'), at(40, '40b'), at(60, '60'), at(10, '10')], false, 'top');
      expect(ids(w)).toEqual(['30', '40', '40b', '45', '50', '60']);
    });

    it('past the bound, lets go of the side given', () => {
      const w = held();
      expect(w.merge([at(51, 'a'), at(52, 'b'), at(53, 'c'), at(54, 'd')], true, 'bottom')).toMatchObject({ added: 4, dropped: 1 });
      expect(ids(w)).toEqual(['d', 'c', 'b', 'a', '50', '40']);
      expect(w.trimmed.bottom).toBe(true);
    });
  });
});
