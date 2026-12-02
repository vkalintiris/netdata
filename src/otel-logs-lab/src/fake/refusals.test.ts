// The fake refuses a query's conditions as the plugin's filter does (`sfsq` `LogsFilter::plan`): condition by
// condition, the key, then a second condition of the same family on that key, then the values; the code, the
// message and the pointer as the plugin words them.

import { describe, expect, it } from 'vitest';
import type { Condition } from '../api/wire';
import { numberOf } from '../lib/number';
import { handle, type FakeContext } from './plugin';

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const ctx: FakeContext = { scenario: 'small', seed: 7, nowMs: NOW };

function refusal(where: unknown[]) {
  const r = handle({ op: 'stats', query: { after: NOW_S - 3600, before: NOW_S, where }, timeline: { step: 600, origin: 0 } }, ctx);
  return r.status === 400 ? JSON.parse(r.body).error : { status: r.status };
}

const C = (key: string, op: string, v: string | (string | null)[]) => (Array.isArray(v) ? { key, op, values: v } : { key, op, value: v }) as Condition;

describe('the fake refuses conditions as the plugin does', () => {
  const families: Record<string, [Condition, Condition]> = {
    'in and not_in': [C('level', 'in', ['info']), C('level', 'not_in', ['warn'])],
    'in and in': [C('attributes.a', 'in', ['x']), C('attributes.a', 'in', ['y'])],
    'contains twice': [C('body', 'contains', 'a'), C('body', 'contains', 'b')],
    'regex twice': [C('body', 'regex', 'a.*'), C('body', 'regex', 'b.*')],
    'gt and gte': [C('attributes.code', 'gt', '1'), C('attributes.code', 'gte', '2')],
    'lt and lte': [C('attributes.code', 'lt', '9'), C('attributes.code', 'lte', '8')],
  };
  for (const [name, [a, b]] of Object.entries(families))
    it(`two conditions of one family on one key: ${name}`, () => {
      expect(refusal([C('attributes.lead', 'contains', 'z'), a, b])).toEqual({
        code: 'repeated_condition',
        message: `\`${b.key}\` has a second \`${b.op}\` condition of the same kind`,
        at: '/query/where/2',
      });
    });

  it('accepts one condition of each family on a key, and the same family on two keys', () => {
    const where = [
      C('attributes.code', 'in', ['1']),
      C('attributes.code', 'gte', '1'),
      C('attributes.code', 'lt', '9'),
      C('attributes.route', 'contains', 'a'),
      C('attributes.route', 'regex', 'a.*'),
      C('attributes.other', 'contains', 'a'),
    ];
    expect(refusal(where)).toEqual({ status: 200 });
  });

  it('checks the key before the family, and the family before the values', () => {
    expect(refusal([C('attributes.code', 'gt', '1'), C('service', 'in', ['a'])])).toEqual({
      code: 'unknown_key',
      message: '`service` is not a key that can be filtered',
      at: '/query/where/1',
    });
    expect(refusal([C('attributes.code', 'gt', '1'), C('attributes.code', 'gte', 'five')])).toMatchObject({ code: 'repeated_condition', at: '/query/where/1' });
  });

  const values: Record<string, [Condition, { code: string; message: string }]> = {
    'an invalid regular expression': [C('body', 'regex', '('), { code: 'invalid_regex', message: expect.stringMatching(/^the regular expression on `body` does not compile: /) as unknown as string }],
    'not a number': [C('attributes.code', 'gt', 'five'), { code: 'invalid_number', message: '`five` in the condition on `attributes.code` is not a number' }],
    // As the plugin (seen on `qd`): a space or a hexadecimal form is not a number.
    'a number with a space': [C('attributes.code', 'gt', ' 12'), { code: 'invalid_number', message: '` 12` in the condition on `attributes.code` is not a number' }],
    'a hexadecimal number': [C('attributes.code', 'lt', '0x10'), { code: 'invalid_number', message: '`0x10` in the condition on `attributes.code` is not a number' }],
    'not a level': [C('level', 'gte', 'loud'), { code: 'unknown_level', message: '`loud` is not a level' }],
    'no values': [C('attributes.code', 'in', []), { code: 'no_values', message: 'the condition on `attributes.code` lists no values' }],
    'an id column with another operator': [C('trace_id', 'not_in', ['ab']), { code: 'operator_not_allowed', message: '`trace_id` takes only `in`, not `not_in`' }],
    'level with contains': [C('level', 'contains', 'e'), { code: 'operator_not_allowed', message: '`level` does not take `contains`' }],
  };
  for (const [name, [c, want]] of Object.entries(values))
    it(`points at the condition for ${name}`, () => expect(refusal([c])).toEqual({ ...want, at: '/query/where/0' }));
});

describe('numbers, as the plugin reads them', () => {
  it('takes signs, fractions and exponents, and nothing else', () => {
    const taken = ['+5', '-3', '.5', '5.', '1.5e3', '12'].map(numberOf);
    expect(taken).toEqual([5, -3, 0.5, 5, 1500, 12]);
    const refused = ['', ' 12', '0x10', '1_000', 'inf', 'NaN', '1e400', 'five'].map(numberOf);
    expect(refused.every((n) => n === null)).toBe(true);
  });
});
