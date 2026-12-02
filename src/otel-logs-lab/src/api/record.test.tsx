// @vitest-environment jsdom
// `record` as features read it: found (the row handed on as it arrived), gone, unreadable, busy retried,
// failed; the hook's retry asks again.
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import { ApiError, type Transport } from './client';
import type { Clock } from './parts';
import { readRecord, useRecord, type RecordView } from './record';
import { SettledCache } from './parts';
import { PartsEnvProvider } from './useParts';
import { validateAnswer } from './validate';
import type { RecordAnswer, RecordRequest } from './wire';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const instant: Clock = { now: () => 0, setTimeout: (fn) => (queueMicrotask(fn), 0), clearTimeout: () => {} };
const REQ: RecordRequest = { op: 'record', id: '1.0.0' };
const big = 'x'.repeat(2_000_000);
const found = {
  record: { id: '1.0.0', t: '1', t_source: 'record' as const, resource: 0, scope: 0, level: null, body: big, fields: [] },
  resource: [['service.name', 'checkout']] as [string, string][],
  scope: { name: null, version: null, attributes: [] },
};

function scripted(answers: unknown[]) {
  const calls: RecordRequest[] = [];
  const transport = (async (_op: string, r: RecordRequest) => {
    calls.push(r);
    const a = answers[Math.min(calls.length - 1, answers.length - 1)];
    if (a instanceof ApiError) throw a;
    return a;
  }) as unknown as Transport;
  return { transport, calls };
}

describe('readRecord', () => {
  it('found: the row handed on as it arrived, its scope in the page form', async () => {
    expect(validateAnswer('record', found)).toEqual([]);
    const r = await readRecord(scripted([found]).transport, REQ);
    expect(r.kind).toBe('found');
    if (r.kind !== 'found') return;
    // Not copied: the same row object, the same body.
    expect(r.row).toBe(found.record);
    expect(r.row.body).toBe(big);
    expect(r.scope).toEqual({ name: '', version: '', attributes: [] });
  });

  it('gone, unreadable, busy retried, failed', async () => {
    expect(await readRecord(scripted([{ gone: true }]).transport, REQ)).toEqual({ kind: 'gone' });
    const issues = [{ kind: 'source_failed' as const, files: 1, detail: 'x' }];
    const unreadable: RecordAnswer = { issues };
    expect(validateAnswer('record', unreadable)).toEqual([]);
    expect(await readRecord(scripted([unreadable]).transport, REQ)).toEqual({ kind: 'unreadable', issues });
    const busy = scripted([{ status: { busy: true, retry_after_ms: 10 } }, { gone: true }]);
    expect(await readRecord(busy.transport, REQ, { clock: instant, random: () => 0.5 })).toEqual({ kind: 'gone' });
    expect(busy.calls).toHaveLength(2);
    const refused = new ApiError({ kind: 'rejected', error: { code: 'invalid_id', message: 'bad id', at: '/id' } });
    expect(await readRecord(scripted([refused]).transport, REQ)).toMatchObject({ kind: 'failed', failure: { kind: 'rejected' }, message: 'bad id (at /id)' });
  });

  it('the validator tells the three answers apart and checks the found row', () => {
    expect(validateAnswer('record', { issues: [] })).toEqual(['.issues: empty']);
    expect(validateAnswer('record', { ...found, record: { ...found.record, resource: 1, cut: [] } })).toEqual(['.record.resource: expected 0', '.record.cut: present while empty']);
    // R11: a record whose answer would pass 8 MiB comes cut, its cut values named.
    expect(validateAnswer('record', { ...found, record: { ...found.record, cut: [['body', 20_971_520]] } })).toEqual([]);
  });
});

describe('useRecord', () => {
  it('unreadable, then found after Retry; idle without an id', async () => {
    const { transport, calls } = scripted([{ issues: [{ kind: 'remote_unavailable', files: 1, detail: 'the download failed' }] }, found]);
    let view!: RecordView;
    let id: string | null = '1.0.0';
    function Probe() {
      view = useRecord(id);
      return null;
    }
    const root = createRoot(document.createElement('div'));
    const render = () => act(async () => root.render(<PartsEnvProvider env={{ transport, cache: new SettledCache() }}><Probe /></PartsEnvProvider>));
    await render();
    await act(async () => new Promise((r) => setTimeout(r, 10)));
    expect(view.kind).toBe('unreadable');
    if (view.kind === 'unreadable') await act(async () => view.kind === 'unreadable' && view.retry());
    await act(async () => new Promise((r) => setTimeout(r, 10)));
    expect(view.kind).toBe('found');
    expect(calls).toHaveLength(2);
    id = null;
    await render();
    expect(view).toEqual({ kind: 'idle' });
    await act(async () => root.unmount());
  });
});
