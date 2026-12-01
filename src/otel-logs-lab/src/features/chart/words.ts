// The chart's own words (design 3.3). The words of coverage, totals and issues are the page's
// (`lib/coverage.ts`); here is what only the chart says: a bar's span and notes, what the issues line
// covers, and the state of the live head.

import type { PartState } from '../../api/parts';
import type { Issue, Seconds, Window } from '../../api/wire';
import { issueWords, newestWords, spanWords } from '../../lib/coverage';
import { civil, formatSeconds, zoneLabel, type Zone } from '../../lib/time';

/** "2026-11-30 05:00:00 – 06:00:00 UTC+02:00"; the date of the end only when it differs. */
export function spanText(start: Seconds, end: Seconds, zone: Zone): string {
  const a = civil(start * 1000, zone);
  const b = civil(end * 1000, zone);
  const sameDay = a.year === b.year && a.month === b.month && a.day === b.day;
  const labelA = zoneLabel(zone, start * 1000);
  const labelB = zoneLabel(zone, end * 1000);
  const endText = formatSeconds(end, zone, { date: !sameDay });
  // Across a daylight-saving change the two ends have different offsets; each is named.
  return labelA === labelB
    ? `${formatSeconds(start, zone)} – ${endText} ${labelA}`
    : `${formatSeconds(start, zone)} ${labelA} – ${endText} ${labelB}`;
}

/** What a bar's notes say, for the hover and the table. */
export function barNotes(b: { partial: boolean; coverage: 'full' | 'part' | 'none'; growing: boolean }, index: number, count: number): string[] {
  const out: string[] = [];
  if (b.partial) {
    const first = index === 0;
    const last = index === count - 1;
    out.push(first && last ? 'partial: the range starts and ends inside it' : first ? 'partial: the range starts inside it' : 'partial: the range ends inside it');
  }
  if (b.coverage === 'none') out.push('not counted yet');
  else if (b.coverage === 'part') out.push('partly counted');
  if (b.growing) out.push('may still grow');
  return out;
}

/**
 * The issues, each saying what it covers: the part of the range counted so far, where other parts of the
 * page (the list) speak of what they read.
 */
export function issueLines(issues: readonly Issue[], by: string | undefined, window: Window, covered: Window | null, done: boolean): string[] {
  const scope = done ? `all ${spanWords(window.before - window.after)}` : newestWords(window, covered);
  const out: string[] = [];
  for (const i of issues) {
    const w = issueWords(i, by ?? null);
    // `uncounted` of another key belongs to the fields panel; without `by` there is no key of the chart's.
    if (w === null || (i.kind === 'uncounted' && by === undefined)) continue;
    out.push(`incomplete, in the counted range (${scope}): ${w}`);
  }
  return out;
}

/** While live: what the chart covers now and when its head was last counted. */
export function liveWords(head: { at: number | null; state: PartState }, window: Window, zone: Zone): string {
  const range = `the chart covers ${spanText(window.after, window.before, zone)}`;
  const asOf = head.at !== null ? `; as of ${formatSeconds(Math.floor(head.at / 1000), zone, { date: false })}` : '';
  const s = head.state;
  const trouble =
    s.kind === 'failed' ? `; the newest part could not be counted again: ${s.message}` : s.kind === 'busy' ? '; the plugin is busy, the newest part waits' : '';
  return `following live: ${range}${asOf}${trouble}`;
}
