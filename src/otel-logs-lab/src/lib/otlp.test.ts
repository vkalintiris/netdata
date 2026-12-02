import { describe, expect, it } from 'vitest';
import type { Row } from '../api/wire';
import { otlpOf } from './otlp';

const T = '1796020496123456789';
const row = (over: Partial<Row> = {}): Row => ({ id: 'r', t: T, t_source: 'record', resource: 0, scope: 0, level: 'error', fields: [], ...over });
const NO_SCOPE = { name: '', version: '', attributes: [] };
type Out = { resourceLogs: { resource: unknown; scopeLogs: { scope: unknown; logRecords: Record<string, unknown>[] }[] }[] };

describe('a record as OTLP JSON', () => {
  it('writes the record, its body tree, attributes, resource and scope', () => {
    const r = row({
      observed: '1796020496200000000',
      severity_number: '17',
      severity_text: 'ERROR',
      event_name: 'payment.failed',
      trace_id: '0af7651916cd43dd8448eb211c80319c',
      span_id: 'b7ad6b7169203331',
      flags: 1,
      fields: [
        ['body.msg', 'paid'],
        ['body.user.name', 'ana'],
        ['body.tags', 'a'],
        ['body.tags', 'b'],
        ['attributes.http.status_code', '500'],
      ],
    });
    const out = otlpOf(r, [['service.name', 'checkout']], { name: 'io.app', version: '1.2', attributes: [] }) as Out;
    const lr = out.resourceLogs[0]!;
    expect(lr.resource).toEqual({ attributes: [{ key: 'service.name', value: { stringValue: 'checkout' } }] });
    expect(lr.scopeLogs[0]!.scope).toEqual({ name: 'io.app', version: '1.2' });
    expect(lr.scopeLogs[0]!.logRecords[0]).toEqual({
      timeUnixNano: T,
      observedTimeUnixNano: '1796020496200000000',
      severityNumber: 17,
      severityText: 'ERROR',
      eventName: 'payment.failed',
      body: {
        kvlistValue: {
          values: [
            { key: 'msg', value: { stringValue: 'paid' } },
            { key: 'user', value: { kvlistValue: { values: [{ key: 'name', value: { stringValue: 'ana' } }] } } },
            { key: 'tags', value: { arrayValue: { values: [{ stringValue: 'a' }, { stringValue: 'b' }] } } },
          ],
        },
      },
      attributes: [{ key: 'http.status_code', value: { stringValue: '500' } }],
      flags: 1,
      traceId: '0af7651916cd43dd8448eb211c80319c',
      spanId: 'b7ad6b7169203331',
    });
  });

  it('leaves out a record time that was not sent, keeps a text body, and dots a node with a value and children', () => {
    const a = otlpOf(row({ t_source: 'observed', body: 'hello', level: null }), [], NO_SCOPE) as Out;
    expect(a.resourceLogs[0]!.scopeLogs[0]).toEqual({ scope: {}, logRecords: [{ observedTimeUnixNano: T, body: { stringValue: 'hello' } }] });
    const b = otlpOf(row({ fields: [['body.a', '1'], ['body.a.b', '2']] }), [], NO_SCOPE) as Out;
    expect(b.resourceLogs[0]!.scopeLogs[0]!.logRecords[0]!.body).toEqual({
      kvlistValue: { values: [{ key: 'a', value: { stringValue: '1' } }, { key: 'a.b', value: { stringValue: '2' } }] },
    });
  });
});
