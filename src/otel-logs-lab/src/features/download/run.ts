// The download's walk (design 3.11): `rows` page by page through the foundation's client and its rules
// (`singleCall`: busy answers and transient failures retried with the runner's delays and cap, aborts),
// each page encoded and written before the next is asked, until the window ends, the user stops, the
// ceiling is reached, or a call or a write fails. Pages are not accumulated: memory stays one page.

import { ApiError, type Transport } from '../../api/client';
import { mergeIssues, singleCall, type CallState, type Clock } from '../../api/parts';
import type { Direction, Issue, NanosText, Next, Query, RowsRequest, Scope, Window } from '../../api/wire';
import type { LoadedRow } from '../../state/rows';
import { csvHeader, encodeRow, type Column, type Format } from './encode';
import type { Ceiling, Sink } from './sinks';

/** The plugin's largest page. */
export const PAGE_ROWS = 500;
/** A page's byte budget: half the plugin's largest, so that a page stays quick to encode. */
export const PAGE_BYTES = 4 * 1024 * 1024;

export interface Progress {
  rows: number;
  bytes: number;
  pages: number;
  /** The time of the last row written: how far back (or forward) the walk has come. */
  reached: NanosText | null;
  /** The part of the window walked so far. */
  covered: Window | null;
  issues: Issue[];
  /** Values the plugin cut at 16 KiB: they are cut in the file too. */
  cutValues: number;
  /** A call waiting on a busy plugin or a transient failure; `null` otherwise. */
  waiting: CallState | null;
}

export type End =
  | { kind: 'complete' }
  | { kind: 'stopped' }
  | { kind: 'ceiling'; which: 'rows' | 'bytes' }
  | { kind: 'failed'; message: string };

export interface DownloadSpec {
  query: Query;
  direction: Direction;
  format: Format;
  /** CSV only. */
  columns: readonly Column[];
}

export interface RunOptions {
  transport: Transport;
  sink: Sink;
  ceiling: Ceiling;
  signal: AbortSignal;
  onProgress?: (p: Progress) => void;
  clock?: Clock;
  random?: () => number;
  pageRows?: number;
}

const EMPTY_SCOPE: Scope = { name: '', version: '', attributes: [] };

export function emptyProgress(): Progress {
  return { rows: 0, bytes: 0, pages: 0, reached: null, covered: null, issues: [], cutValues: 0, waiting: null };
}

function concat(parts: Uint8Array[], size: number): Uint8Array {
  const out = new Uint8Array(size);
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export async function runDownload(spec: DownloadSpec, o: RunOptions): Promise<{ end: End; progress: Progress }> {
  const encoder = new TextEncoder();
  let p = emptyProgress();
  const emit = (patch: Partial<Progress>) => {
    p = { ...p, ...patch };
    o.onProgress?.(p);
  };

  const finish = async (end: End): Promise<{ end: End; progress: Progress }> => {
    try {
      await o.sink.close();
    } catch (e) {
      if (end.kind !== 'failed') end = { kind: 'failed', message: `Closing the file failed: ${String(e)}` };
    }
    emit({ waiting: null });
    return { end, progress: p };
  };

  const write = async (bytes: Uint8Array): Promise<string | null> => {
    try {
      await o.sink.write(bytes);
      return null;
    } catch (e) {
      return `Writing the file failed: ${e instanceof Error ? e.message : String(e)}`;
    }
  };

  if (spec.format === 'csv') {
    const header = encoder.encode(csvHeader(spec.columns));
    const failed = await write(header);
    if (failed) return finish({ kind: 'failed', message: failed });
    emit({ bytes: header.length });
  }

  let next: Next | undefined;
  for (;;) {
    if (o.signal.aborted) return finish({ kind: 'stopped' });
    const request: RowsRequest = {
      op: 'rows',
      query: spec.query,
      limit: o.pageRows ?? PAGE_ROWS,
      direction: spec.direction,
      max_bytes: PAGE_BYTES,
      ...(next ? { next } : {}),
    };
    let answer;
    try {
      answer = await singleCall(o.transport, 'rows', request, {
        signal: o.signal,
        onState: (s) => emit({ waiting: s }),
        ...(o.clock ? { clock: o.clock } : {}),
        ...(o.random ? { random: o.random } : {}),
      });
    } catch (e) {
      if (o.signal.aborted || (e instanceof ApiError && e.detail.kind === 'aborted')) return finish({ kind: 'stopped' });
      return finish({ kind: 'failed', message: e instanceof Error ? e.message : String(e) });
    }

    // Encode the page, stopping at the row that would pass the ceiling.
    const parts: Uint8Array[] = [];
    let size = 0;
    let rows = p.rows;
    let cut = p.cutValues;
    let reached = p.reached;
    let hit: 'rows' | 'bytes' | null = null;
    for (const row of answer.rows) {
      if (rows >= o.ceiling.rows) {
        hit = 'rows';
        break;
      }
      const lr: LoadedRow = { row, resource: answer.resources[row.resource] ?? [], scope: answer.scopes[row.scope] ?? EMPTY_SCOPE };
      const bytes = encoder.encode(encodeRow(lr, spec.format, spec.columns));
      if (p.bytes + size + bytes.length > o.ceiling.bytes) {
        hit = 'bytes';
        break;
      }
      parts.push(bytes);
      size += bytes.length;
      rows++;
      cut += row.cut?.length ?? 0;
      reached = row.t;
    }
    if (parts.length > 0) {
      const failed = await write(concat(parts, size));
      if (failed) return finish({ kind: 'failed', message: failed });
    }
    const c = answer.status.covered;
    const covered = c ? (p.covered ? { after: Math.min(p.covered.after, c.after), before: Math.max(p.covered.before, c.before) } : { ...c }) : p.covered;
    emit({
      rows,
      bytes: p.bytes + size,
      pages: p.pages + 1,
      reached,
      cutValues: cut,
      covered,
      issues: answer.status.issues ? mergeIssues(p.issues, answer.status.issues) : p.issues,
      waiting: null,
    });

    const complete = answer.status.complete || !answer.status.next;
    // Rows were left out of this page: the ceiling, even on the window's last page.
    if (hit) return finish({ kind: 'ceiling', which: hit });
    if (complete) return finish({ kind: 'complete' });
    if (rows >= o.ceiling.rows) return finish({ kind: 'ceiling', which: 'rows' });
    next = answer.status.next;
  }
}
