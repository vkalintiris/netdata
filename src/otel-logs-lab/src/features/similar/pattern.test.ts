import { describe, expect, it } from 'vitest';
import type { Row } from '../../api/wire';
import { fixedText, MAX_CHARS, patternOfRow, patternOfText } from './pattern';

const cases: Record<string, [line: string, pattern: string]> = {
  'route, status and duration': ['GET /api/items/4821 200 in 37ms', 'GET /api/items/<num> <num> in <num>ms'],
  'ids inside words': ['user u-482193 logged in', 'user u-<num> logged in'],
  'hexadecimal order id': ['order o-3fa9c0b1d2 placed by u-100231', 'order o-<hex> placed by u-<num>'],
  'IPv4 with port': ['connection refused to 10.0.12.7:5432', 'connection refused to <ip>'],
  'host name keeps its words': ['retrying request to db-3.internal (attempt 2)', 'retrying request to db-<num>.internal (attempt <num>)'],
  'IPv6 compressed': ['peer fe80::1ff:fe23:4567:890a closed the stream', 'peer <ip> closed the stream'],
  'IPv6 full': ['bind 2001:0db8:85a3:0000:0000:8a2e:0370:7334 ok', 'bind <ip> ok'],
  UUID: ['job 123e4567-e89b-12d3-a456-426614174000 finished', 'job <uuid> finished'],
  'trace id': ['trace 4bf92f3577b34da6a3ce929d0e0e4736 sampled', 'trace <hex> sampled'],
  '0x pointer': ['segfault at 0x7ffd5e8c3a10', 'segfault at <hex>'],
  'ISO timestamp with zone': ['token expired at 2026-11-30T12:34:56.789Z for k481', 'token expired at <time> for k<num>'],
  'date and time with offset': ['backup started 2026-11-30 01:02:03+02:00', 'backup started <time>'],
  'time of day': ['cron ran at 04:05:06.120', 'cron ran at <time>'],
  'double-quoted text': ['unknown field "customer.tier" in request', 'unknown field "<str>" in request'],
  'single-quoted text and an apostrophe': ["can't open 'data/x.db': denied", "can't open '<str>': denied"],
  'long token': ['session eyJhbGciOiJIUzI1NiJ9abc123def456ghi expired', 'session <long> expired'],
  'pod name': ['pulled image for payment-service-6d4f8b7c9-x2kqp', 'pulled image for <long>'],
  'decimal number': ['cache hit ratio 0.83', 'cache hit ratio <num>'],
  'spaces collapse': ['  queue   depth 412\tabove 100 ', 'queue depth <num> above <num>'],
  'no variable part': ['payment failed: timeout', 'payment failed: timeout'],
  'stack trace: the first line only': [
    'unhandled exception in chargeCard\n\tat com.example.pay.chargeCard(Source.java:120)',
    'unhandled exception in chargeCard',
  ],
  'a word that looks hexadecimal stays': ['deadbeef cafe facade', 'deadbeef cafe facade'],
};

describe('patternOfText', () => {
  for (const [name, [line, pattern]] of Object.entries(cases)) {
    it(name, () => expect(patternOfText(line)).toBe(pattern));
  }

  it('lines of one statement share a pattern', () => {
    const lines = ['GET /api/items/1 200 in 4ms', 'GET /api/items/9999 404 in 3210ms', 'GET /api/items/77 201 in 12ms'];
    expect(new Set(lines.map(patternOfText)).size).toBe(1);
  });

  it('reads at most MAX_CHARS of the first line', () => {
    const long = 'x '.repeat(MAX_CHARS);
    expect(patternOfText(long).length).toBeLessThanOrEqual(MAX_CHARS);
  });
});

const row = (r: Partial<Row>): Row => ({ id: 'a', t: '1', t_source: 'record', resource: 0, scope: 0, level: 'info', fields: [], ...r });

describe('patternOfRow', () => {
  const cases: Record<string, [Partial<Row>, string]> = {
    'a text message': [{ body: 'processed batch of 12 items', fields: [['attributes.thread.name', 'worker-3']] }, 'processed batch of <num> items'],
    'a map body: its keys, body first, each once': [
      {
        fields: [
          ['attributes.code.function', 'loadCart'],
          ['body.note', 'cache hit'],
          ['body.tags', 'beta'],
          ['body.tags', 'eu'],
          ['body.user.id', 'u-1'],
        ],
      },
      'note=<*> tags=<*> user.id=<*> code.function=<*>',
    ],
    "a map body with a message leaf: the leaf's text": [{ fields: [['body.user.id', 'u-1'], ['body.msg', 'cache hit for k481']] }, 'cache hit for k<num>'],
    'an empty text body falls back to keys': [{ body: '', fields: [['attributes.k', 'v']] }, 'k=<*>'],
    'nothing at all': [{}, '(empty record)'],
  };
  for (const [name, [r, pattern]] of Object.entries(cases)) {
    it(name, () => expect(patternOfRow(row(r))).toBe(pattern));
  }
});

describe('fixedText', () => {
  const cases: Record<string, [line: string | null, want: string | null]> = {
    'the longest run between placeholders': ['GET /api/items/4821 200 in 37ms', 'GET /api/items/'],
    'a line with no variable part': ['payment failed: timeout', 'payment failed: timeout'],
    'as written in the line, not as the pattern cased it': ['Connection refused to 10.0.0.1:5432', 'Connection refused to'],
    'runs too short or without a letter': ['12 34 5', null],
    'the pattern collapsed spaces the line has: the next run that the line holds': ['job   started for u-12 in pool alpha', 'in pool alpha'],
    'a record without a text message': [null, null],
  };
  for (const [name, [line, want]] of Object.entries(cases))
    it(name, () => expect(fixedText(line === null ? 'msg=<*>' : patternOfText(line), line)).toBe(want));
});
