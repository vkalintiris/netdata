// The download's words: where the file goes, the ceiling, the progress and an honest end.

import type { Direction } from '../../api/wire';
import { num, plural } from '../../lib/coverage';
import type { End, Progress } from './run';
import { CEILINGS, type Sink } from './sinks';

/** Decimal units, as the ceiling is stated ("1 GB"). */
export function bytesWords(n: number): string {
  if (n < 1000) return `${num(n)} B`;
  const units: [string, number][] = [
    ['GB', 1e9],
    ['MB', 1e6],
    ['kB', 1e3],
  ];
  const [u, s] = units.find(([, s]) => n >= s)!;
  return `${(n / s).toLocaleString('en-US', { maximumFractionDigits: n / s < 10 ? 1 : 0 })} ${u}`;
}

export function ceilingWords(kind: Sink['kind']): string {
  const c = CEILINGS[kind];
  return `${num(c.rows)} rows or ${bytesWords(c.bytes)}`;
}

export function wayWords(kind: Sink['kind']): string {
  return kind === 'disk'
    ? `Rows are written to a file you choose, page by page as they arrive. It stops at ${ceilingWords('disk')}.`
    : `This browser cannot write a file as rows arrive, so rows are collected in memory and saved as one file when the download ends. It stops at ${ceilingWords('memory')}.`;
}

export function directionWords(d: Direction): string {
  return d === 'backward' ? 'newest first' : 'oldest first';
}

export function progressWords(p: Progress): string {
  return `${plural(p.rows, 'row')}, ${bytesWords(p.bytes)}`;
}

/** The end in one sentence; anything short of complete says the file is partial. */
export function endWords(end: End, p: Progress, kind: Sink['kind']): string {
  const what = `${plural(p.rows, 'row')} (${bytesWords(p.bytes)})`;
  const saved = kind === 'disk' ? 'written to the file' : p.bytes > 0 ? 'saved' : 'collected, so no file was saved';
  switch (end.kind) {
    case 'complete':
      return `Complete: every matching record, ${what}, ${saved}.`;
    case 'stopped':
      return `Stopped by you: the file is partial. ${what} ${saved}.`;
    case 'ceiling':
      return `Stopped at the ceiling of ${end.which === 'rows' ? `${num(CEILINGS[kind].rows)} rows` : bytesWords(CEILINGS[kind].bytes)}: the file is partial. ${what} ${saved}. Narrow the range or the conditions to get the rest.`;
    case 'failed':
      return `Failed: ${end.message} The file is partial: ${what} ${saved}.`;
  }
}
