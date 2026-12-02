import { describe, expect, it } from 'vitest';
import type { Row } from '../api/wire';
import type { LoadedRow } from '../state/rows';
import { messageFieldOf, messageOf, messageText, pairKeys, pairsOf, rowText, serviceOf, valuesAt, valuesOrNone } from './row';

const row = (over: Partial<Row> = {}): Row => ({ id: 'r', t: '1796020496123456789', t_source: 'record', resource: 0, scope: 0, level: 'error', fields: [], ...over });
const loaded = (r: Row, svc: string | null = 'api'): LoadedRow => ({
  row: r,
  resource: svc === null ? [] : [['service.name', svc]],
  scope: { name: '', version: '', attributes: [['lib', 'x']] },
});

describe('a row in words', () => {
  const pairs = row({ fields: [['attributes.user', 'ana'], ['body.code', 'hi'], ['attributes.user', 'bo'], ['other', 'z']] });

  it('gives the message, or the pairs: the body\'s leaves, then the attributes', () => {
    expect(messageOf(row({ body: 'text' }))).toBe('text');
    expect(messageOf(row({ body: '' }))).toBeNull();
    expect(pairsOf(pairs)).toEqual([['body.code', 'hi'], ['attributes.user', 'ana'], ['attributes.user', 'bo']]);
    expect(pairKeys(pairs)).toEqual(['body.code', 'attributes.user']);
    expect(messageText(pairs)).toBe('code=hi user=ana user=bo');
  });

  const cases: Record<string, { fields: [string, string][]; want: { key: string; nth: number; text: string } | null }> = {
    'no leaf named like a message: the pairs': { fields: [['body.message_type', 'update'], ['attributes.message', 'x']], want: null },
    'the shallowest leaf wins': {
      fields: [['body.a.b.message', 'deep'], ['body.data.text', 'shallow'], ['body.msg_id', '1']],
      want: { key: 'body.data.text', nth: 0, text: 'shallow' },
    },
    'the first in record order among equals': {
      fields: [['body.x.msg', 'first'], ['body.y.message', 'second']],
      want: { key: 'body.x.msg', nth: 0, text: 'first' },
    },
    "an array's item counts, after an empty one": {
      fields: [['body.lines[].text', ''], ['body.lines[].text', 'line']],
      want: { key: 'body.lines[].text', nth: 1, text: 'line' },
    },
    'an empty leaf is not a message': {
      fields: [['body.text', ''], ['body.post.text', 'hello']],
      want: { key: 'body.post.text', nth: 0, text: 'hello' },
    },
  };
  for (const [name, c] of Object.entries(cases))
    it(`finds the message of a map body: ${name}`, () => {
      expect(messageFieldOf(row({ fields: c.fields }))).toEqual(c.want);
    });

  it('a text body is the message before any leaf, and a leaf is the message text', () => {
    expect(messageFieldOf(row({ body: 'text', fields: [['body.msg', 'leaf']] }))).toEqual({ key: 'body', nth: 0, text: 'text' });
    expect(messageText(row({ fields: [['body.id', '7'], ['body.event.message', 'disk full']] }))).toBe('disk full');
  });

  it('finds the service and the values at a path', () => {
    expect(serviceOf(loaded(pairs))).toBe('api');
    expect(serviceOf(loaded(pairs, null))).toBeNull();
    expect(valuesAt(loaded(pairs), 'attributes.user')).toEqual(['ana', 'bo']);
    expect(valuesAt(loaded(pairs), 'resource.attributes.service.name')).toEqual(['api']);
    expect(valuesAt(loaded(pairs), 'scope.attributes.lib')).toEqual(['x']);
    expect(valuesAt(loaded(pairs), 'scope.name')).toEqual([]);
    expect(valuesAt(loaded(row({ severity_text: '' })), 'severity_text')).toEqual(['']);
    expect(valuesOrNone(loaded(pairs), 'trace_id')).toEqual([null]);
  });

  it('copies a whole row', () => {
    const text = rowText(loaded(pairs), 'utc', { view: 'lines' });
    expect(text.endsWith(' api code=hi user=ana user=bo')).toBe(true);
    expect(text.startsWith('2026-')).toBe(true);
    expect(rowText(loaded(pairs), 'utc', { view: 'table', cols: ['attributes.user', 'trace_id'] }).split('\t').slice(1)).toEqual(['ana, bo', '']);
  });
});
