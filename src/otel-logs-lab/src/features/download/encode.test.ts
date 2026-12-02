import { describe, expect, it } from 'vitest';
import type { Row } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import { csvField, csvHeader, csvRow, fileName, ndjsonLine, timeCell, type Column } from './encode';

describe('csvField', () => {
  const cases: Record<string, [string, string, exact?: boolean]> = {
    plain: ['checkout', 'checkout'],
    empty: ['', ''],
    comma: ['a,b', '"a,b"'],
    quote: ['say "hi"', '"say ""hi"""'],
    'line feed': ['line 1\nline 2', '"line 1\nline 2"'],
    'carriage return': ['a\rb', '"a\rb"'],
    'leading space': [' x', '" x"'],
    'trailing tab': ['x\t', '"x\t"'],
    'inner space and unicode': ['ünï code', 'ünï code'],
    'a formula gets a leading apostrophe': ['=1+1', "'=1+1"],
    'so does a plus': ['+1', "'+1"],
    'a minus': ['-5', "'-5"],
    'an at sign': ['@SUM(A1)', "'@SUM(A1)"],
    'the apostrophe inside the quotes': ['=A1,B1', '"\'=A1,B1"'],
    'a sign later in the value': ['a=b', 'a=b'],
    'a leading tab or carriage return counts as a formula start': ['\t=1+1', "'\t=1+1"],
    'exact: a formula as sent': ['=1+1', '=1+1', true],
    'exact: a minus as sent': ['-5', '-5', true],
  };
  for (const [name, [value, want, exact]] of Object.entries(cases)) it(name, () => expect(csvField(value, exact)).toBe(want));
});

const row: Row = {
  id: 'r1',
  t: '1764633599123456789',
  t_source: 'record',
  resource: 0,
  scope: 0,
  severity_text: 'ERROR',
  severity_number: '17',
  level: 'error',
  trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
  span_id: '00f067aa0ba902b7',
  observed: '1764633599200000000',
  flags: 1,
  body: 'payment failed: "timeout", retry\nat pay()',
  fields: [
    ['attributes.http.route', '/pay'],
    ['attributes.tags', 'a'],
    ['attributes.tags', 'b,c'],
  ],
};
const lr: LoadedRow = {
  row,
  resource: [
    ['service.name', 'checkout'],
    ['host.name', 'n12'],
  ],
  scope: { name: 'io.pay', version: '1.2', attributes: [['lib', 'x']] },
};

describe('CSV rows', () => {
  const columns: Column[] = ['time', 'level', 'service', 'message', { path: 'attributes.tags' }, { path: 'resource.attributes.host.name' }, { path: 'attributes.missing' }];

  it('has a header with the columns, time in UTC', () => {
    expect(csvHeader(columns)).toBe('time (UTC),level,service,message,attributes.tags,resource.attributes.host.name,attributes.missing\r\n');
  });

  it('guards a column title that starts like a formula: a field name is text chosen by whoever sent it', () => {
    expect(csvHeader(['time', { path: '=cmd' }])).toBe("time (UTC),'=cmd\r\n");
  });

  it('writes one record per line with RFC 4180 escaping; several values as a JSON array; no value empty', () => {
    expect(csvRow(lr, columns)).toBe(
      '2025-12-01T23:59:59.123456789Z,error,checkout,"payment failed: ""timeout"", retry\nat pay()","[""a"",""b,c""]",n12,\r\n',
    );
  });

  it('writes the time in UTC with its zone', () => {
    expect(timeCell('1764633599000000001')).toBe('2025-12-01T23:59:59.000000001Z');
  });

  it('writes the message leaf of a map body, else its pairs', () => {
    const map: LoadedRow = { ...lr, row: { ...row, body: undefined, level: null, fields: [['body.msg', 'hi'], ['body.user.id', 'u-1'], ['attributes.k', 'v']] } };
    expect(csvRow(map, ['level', 'message'])).toBe(',hi\r\n');
    const pairs: LoadedRow = { ...map, row: { ...map.row, fields: [['body.note', 'hi'], ['body.user.id', 'u-1'], ['attributes.k', 'v']] } };
    expect(csvRow(pairs, ['level', 'message'])).toBe(',note=hi user.id=u-1 k=v\r\n');
  });
});

describe('NDJSON', () => {
  it('is one OTLP object per line with resource and scope, the record panel’s shape', () => {
    const line = ndjsonLine(lr);
    expect(line.endsWith('\n')).toBe(true);
    expect(line.slice(0, -1)).not.toContain('\n');
    expect(JSON.parse(line)).toEqual({
      resourceLogs: [
        {
          resource: {
            attributes: [
              { key: 'service.name', value: { stringValue: 'checkout' } },
              { key: 'host.name', value: { stringValue: 'n12' } },
            ],
          },
          scopeLogs: [
            {
              scope: { name: 'io.pay', version: '1.2', attributes: [{ key: 'lib', value: { stringValue: 'x' } }] },
              logRecords: [
                {
                  timeUnixNano: '1764633599123456789',
                  observedTimeUnixNano: '1764633599200000000',
                  severityNumber: 17,
                  severityText: 'ERROR',
                  body: { stringValue: 'payment failed: "timeout", retry\nat pay()' },
                  attributes: [
                    { key: 'http.route', value: { stringValue: '/pay' } },
                    { key: 'tags', value: { arrayValue: { values: [{ stringValue: 'a' }, { stringValue: 'b,c' }] } } },
                  ],
                  flags: 1,
                  traceId: '4bf92f3577b34da6a3ce929d0e0e4736',
                  spanId: '00f067aa0ba902b7',
                },
              ],
            },
          ],
        },
      ],
    });
  });

  it('writes a map body as a key-value list, and no record time when the row’s time is not the record’s', () => {
    const map: LoadedRow = {
      ...lr,
      row: { ...row, t_source: 'observed', observed: undefined, body: undefined, fields: [['body.user.name', 'ana'], ['body.ok', 'true']] },
    };
    const rec = (JSON.parse(ndjsonLine(map)) as { resourceLogs: { scopeLogs: { logRecords: Record<string, unknown>[] }[] }[] }).resourceLogs[0]!.scopeLogs[0]!.logRecords[0]!;
    expect(rec.timeUnixNano).toBeUndefined();
    expect(rec.observedTimeUnixNano).toBe(row.t);
    expect(rec.body).toEqual({
      kvlistValue: {
        values: [
          { key: 'user', value: { kvlistValue: { values: [{ key: 'name', value: { stringValue: 'ana' } }] } } },
          { key: 'ok', value: { stringValue: 'true' } },
        ],
      },
    });
  });
});

it('names the file after the window', () => {
  expect(fileName('csv', 10, 20)).toBe('otel-logs-1970-01-01T00-00-10Z-to-1970-01-01T00-00-20Z.csv');
});
