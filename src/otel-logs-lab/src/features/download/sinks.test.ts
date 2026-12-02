import { describe, expect, it } from 'vitest';
import { memorySink, pickDiskSink } from './sinks';
import { bytesWords, endWords } from './words';
import { emptyProgress } from './run';

describe('sinks', () => {
  it('writes to the picked file page by page and closes it', async () => {
    const log: string[] = [];
    const picker = async (o: { suggestedName: string }) => ({
      name: `picked-${o.suggestedName}`,
      createWritable: async () => ({
        write: async (b: Uint8Array) => void log.push(new TextDecoder().decode(b)),
        close: async () => void log.push('closed'),
      }),
    });
    const sink = (await pickDiskSink('a.csv', 'text/csv', 'csv', picker))!;
    expect(sink.kind).toBe('disk');
    expect(sink.name).toBe('picked-a.csv');
    await sink.write(new TextEncoder().encode('x\r\n'));
    await sink.write(new TextEncoder().encode('y\r\n'));
    await sink.close();
    expect(log).toEqual(['x\r\n', 'y\r\n', 'closed']);
  });

  it('a cancelled picker starts nothing', async () => {
    const picker = async () => {
      throw new DOMException('cancelled', 'AbortError');
    };
    expect(await pickDiskSink('a.csv', 'text/csv', 'csv', picker)).toBeNull();
  });

  it('collects in memory and saves one file at the end; nothing collected saves nothing', async () => {
    const saved: [string, string][] = [];
    const save = (name: string, blob: Blob) => void blob.text().then((t) => saved.push([name, t]));
    const sink = memorySink('b.ndjson', 'application/x-ndjson', save);
    await sink.write(new TextEncoder().encode('{"a":1}\n'));
    await sink.write(new TextEncoder().encode('{"a":2}\n'));
    await sink.close();
    await new Promise((r) => setTimeout(r, 0));
    expect(saved).toEqual([['b.ndjson', '{"a":1}\n{"a":2}\n']]);
    const empty = memorySink('c', 'text/csv', save);
    await empty.close();
    await new Promise((r) => setTimeout(r, 0));
    expect(saved).toHaveLength(1);
  });
});

describe('words', () => {
  it('states bytes in the units of the ceiling', () => {
    expect([999, 1000, 12_345, 1_500_000, 1e9].map(bytesWords)).toEqual(['999 B', '1 kB', '12 kB', '1.5 MB', '1 GB']);
  });

  it('says what the end is and that a file short of complete is partial', () => {
    const p = { ...emptyProgress(), rows: 1200, bytes: 2_400_000 };
    const cases: Record<string, [Parameters<typeof endWords>[0], 'disk' | 'memory', string]> = {
      complete: [{ kind: 'complete' }, 'disk', 'Complete: every matching record, 1,200 rows (2.4 MB), written to the file.'],
      stopped: [{ kind: 'stopped' }, 'memory', 'Stopped by you: the file is partial. 1,200 rows (2.4 MB) saved.'],
      ceiling: [
        { kind: 'ceiling', which: 'rows' },
        'memory',
        'Stopped at the ceiling of 100,000 rows: the file is partial. 1,200 rows (2.4 MB) saved. Narrow the range or the conditions to get the rest.',
      ],
      failed: [{ kind: 'failed', message: 'The agent cannot be reached.' }, 'disk', 'Failed: The agent cannot be reached. The file is partial: 1,200 rows (2.4 MB) written to the file. What was written stays valid: every row in it is whole.'],
    };
    for (const [name, [end, kind, want]] of Object.entries(cases)) expect(endWords(end, p, kind), name).toBe(want);
    expect(endWords({ kind: 'failed', message: 'x.' }, emptyProgress(), 'memory')).toBe('Failed: x. The file is partial: 0 rows (0 B) collected, so no file was saved.');
  });
});
