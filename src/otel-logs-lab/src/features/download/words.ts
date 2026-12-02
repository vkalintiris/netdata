// The download's words: where the file goes, the ceiling, the progress and an honest end.

import type { Direction } from '../../api/wire';
import { leftWords, num, plural } from '../../lib/coverage';
import type { End, Progress, TimeLeft } from './run';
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
  const at = `It stops at ${ceilingWords(kind)}: the file then holds the rows up to that point, and the end says it is partial.`;
  return kind === 'disk'
    ? `Rows are written to a file you choose, page by page as they arrive. ${at}`
    : `This browser cannot write a file as rows arrive, so rows are collected in memory and saved as one file when the download ends. ${at}`;
}

/** The count of the question in words, with what the ceiling will do to it. */
export function countWords(total: number | null, done: boolean, kind: Sink['kind']): string {
  if (total === null) return 'The number of matching records is not counted yet.';
  const c = CEILINGS[kind].rows;
  if (!done) return `At least ${plural(total, 'record')} match (still counting).${total > c ? ` That is more than the ceiling: the file will stop at ${num(c)} rows.` : ''}`;
  if (total > c) return `${plural(total, 'record')} match: more than the ceiling, so the file will stop at ${num(c)} rows.`;
  return `${plural(total, 'record')} match.`;
}

/**
 * The count while the page follows live: the matches now. The range is fixed when the download starts, so
 * lines that arrive before then are in the file too.
 */
export function liveCountWords(total: number | null, done: boolean, kind: Sink['kind']): string {
  const later = 'Lines that arrive before you start are in the file too.';
  if (total === null) return `The number of matching records is not counted yet. ${later}`;
  const c = CEILINGS[kind].rows;
  return `${plural(total, 'record')} match now${done ? '' : ' (still counting)'}. ${later}${total > c ? ` The file will stop at ${num(c)} rows.` : ''}`;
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
    case 'count':
      return `Done: the first ${what}, as asked, ${saved}. More records match.`;
    case 'ceiling':
      return `Stopped at the ceiling of ${end.which === 'rows' ? `${num(CEILINGS[kind].rows)} rows` : bytesWords(CEILINGS[kind].bytes)}: the file is partial. ${what} ${saved}. Narrow the range or the conditions to get the rest.`;
    case 'failed':
      return `Failed: ${end.message} The file is partial: ${what} ${saved}.${p.rows > 0 ? ' What was written stays valid: every row in it is whole.' : ''}`;
  }
}

/** The end in a few words, for the toast (the dialog may be closed). */
export function endNotice(end: End, p: Progress): string {
  const rows = plural(p.rows, 'row');
  switch (end.kind) {
    case 'complete':
      return `Download complete: ${rows}.`;
    case 'stopped':
      return `Download stopped: ${rows}, the file is partial.`;
    case 'count':
      return `Download done: the first ${rows}, as asked.`;
    case 'ceiling':
      return `Download stopped at its ceiling: ${rows}, the file is partial.`;
    case 'failed':
      return `Download failed after ${rows}: the file is partial.`;
  }
}

/** The time left (rows at the rate so far, or roughly the range still to walk), and the ceiling the file will stop at. */
export function leftWordsOf(left: TimeLeft | null, p: Progress, kind: Sink['kind'], asked: number | null = null): string {
  if (left === null) return 'time left: not known yet';
  const time = left.rough ? `${leftWords(left.ms)}, judged from the part of the range walked so far` : leftWords(left.ms);
  if (!left.stopsAt) return time;
  if (asked !== null && left.stopsAt.which === 'rows' && asked <= CEILINGS[kind].rows) return `${time}, for the first ${num(asked)} rows asked.`;
  const c = CEILINGS[kind];
  const which = left.stopsAt.which === 'rows' ? `the ceiling of ${num(c.rows)} rows` : `the ceiling of ${bytesWords(c.bytes)}`;
  const perRow = left.stopsAt.which === 'bytes' ? ` (about ${num(left.stopsAt.rows)} rows at ${bytesWords(p.bytes / p.rows)} a row so far)` : '';
  return `${time}. More records match than fit: the file will stop at ${which}${perRow}.`;
}
