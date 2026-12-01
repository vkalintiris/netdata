import { describe, expect, it } from 'vitest';
import type { Row } from '../api/wire';
import type { LoadedRow } from '../state/rows';
import { messageOf, messageText, pairKeys, pairsOf, rowText, serviceOf, valuesAt, valuesOrNone } from './row';

const row = (over: Partial<Row> = {}): Row => ({ id: 'r', t: '1796020496123456789', t_source: 'record', resource: 0, scope: 0, level: 'error', fields: [], ...over });
const loaded = (r: Row, svc: string | null = 'api'): LoadedRow => ({
  row: r,
  resource: svc === null ? [] : [['service.name', svc]],
  scope: { name: '', version: '', attributes: [['lib', 'x']] },
});

describe('a row in words', () => {
  const pairs = row({ fields: [['attributes.user', 'ana'], ['body.msg', 'hi'], ['attributes.user', 'bo'], ['other', 'z']] });

  it('gives the message, or the pairs: the body\'s leaves, then the attributes', () => {
    expect(messageOf(row({ body: 'text' }))).toBe('text');
    expect(messageOf(row({ body: '' }))).toBeNull();
    expect(pairsOf(pairs)).toEqual([['body.msg', 'hi'], ['attributes.user', 'ana'], ['attributes.user', 'bo']]);
    expect(pairKeys(pairs)).toEqual(['body.msg', 'attributes.user']);
    expect(messageText(pairs)).toBe('msg=hi user=ana user=bo');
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
    expect(text.endsWith(' api msg=hi user=ana user=bo')).toBe(true);
    expect(text.startsWith('2026-')).toBe(true);
    expect(rowText(loaded(pairs), 'utc', { view: 'table', cols: ['attributes.user', 'trace_id'] }).split('\t').slice(1)).toEqual(['ana, bo', '']);
  });
});
