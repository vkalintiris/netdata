// The chart's own words (design 3.3). The words of coverage, totals and issues are the page's
// (`lib/coverage.ts`); here is what only the chart says: a bar's span and notes, what the issues line
// covers, and the state of the live head.

import type { PartState } from '../../api/parts';
import type { Issue, Seconds, Window } from '../../api/wire';
import { plural, scopedIssueLines } from '../../lib/coverage';
import { shortName } from '../../lib/fieldpath';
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
export function barNotes(
  b: { partial: boolean; coverage: 'full' | 'part' | 'none'; growing: boolean },
  index: number,
  count: number,
  lateSeconds: number | null = null,
): string[] {
  const out: string[] = [];
  if (b.partial) {
    const first = index === 0;
    const last = index === count - 1;
    out.push(first && last ? 'partial: the range starts and ends inside it' : first ? 'partial: the range starts inside it' : 'partial: the range ends inside it');
  }
  if (b.coverage === 'none') out.push('not counted yet');
  else if (b.coverage === 'part') out.push('partly counted');
  if (b.growing) out.push(growWords(lateSeconds));
  return out;
}

/**
 * Why a bar may still grow: the agent accepts records that arrive this long after their own time
 * (`now − settled_before`), so the count of a bar newer than that is not final, even when nothing late
 * arrives.
 */
export function growWords(lateSeconds: number | null): string {
  if (lateSeconds === null || lateSeconds <= 0) return 'may still grow: records of this time may still arrive';
  const h = lateSeconds / 3600;
  const span = h >= 1 ? plural(Math.round(h), 'hour') : plural(Math.max(1, Math.round(lateSeconds / 60)), 'minute');
  return `may still grow: the agent still accepts records of this time (up to ${span} late)`;
}

/** The issues as lines that name the counted range; `uncounted` issues reach the chart only for its own `by`. */
export function issueLines(issues: readonly Issue[], by: string | undefined): string[] {
  return scopedIssueLines(issues, 'counted', by ?? null);
}

/** What "values not listed" holds, for its legend entry. */
export function unlistedWords(by: string): string {
  return `the values of ${shortName(by)} not among the 200 most frequent are counted together; they are in the total`;
}

/**
 * What Stop and Continue also act on: the counts of the open fields that share the chart's request
 * (`sharedWith` holds the section keys; values sections start with "v"). The question's total is never
 * among them. `null` when only the chart is served.
 */
export function sharedWords(sharedWith: readonly string[]): string | null {
  let fields = 0;
  for (const key of sharedWith) if ((JSON.parse(key) as unknown[])[0] === 'v') fields++;
  if (fields === 0) return null;
  return fields === 1 ? '(also the count of the open field)' : `(also the counts of the ${fields} open fields)`;
}

/** While live (or paused in it): what the chart covers now and when its head was last counted. */
export function liveWords(head: { at: number | null; state: PartState }, window: Window, zone: Zone, paused = false): string {
  const range = `the chart covers ${spanText(window.after, window.before, zone)}`;
  const asOf = head.at !== null ? `; as of ${formatSeconds(Math.floor(head.at / 1000), zone, { date: false })}` : '';
  const s = head.state;
  const trouble =
    s.kind === 'failed' ? `; the newest part could not be counted again: ${s.message}` : s.kind === 'busy' ? '; the plugin is busy, the newest part waits' : '';
  return `${paused ? 'live paused' : 'following live'}: ${range}${asOf}${trouble}`;
}

const pad = (n: number) => String(n).padStart(2, '0');

/**
 * The time axis' labels in the zone of display, on the page's 24-hour clock: "14:00", with the date
 * ("11-28") under the first label and under every label that starts a new day; dates alone for ticks a day
 * or more apart; seconds only when ticks are less than a minute apart.
 */
export function axisLabels(splits: readonly number[], incr: number, zone: Zone): string[] {
  const out: string[] = [];
  let prevDay = '';
  for (const s of splits) {
    const c = civil(s * 1000, zone);
    const day = `${pad(c.month)}-${pad(c.day)}`;
    if (incr >= 86_400) {
      out.push(day);
      continue;
    }
    const time = incr < 60 ? `${pad(c.hour)}:${pad(c.minute)}:${pad(c.second)}` : `${pad(c.hour)}:${pad(c.minute)}`;
    out.push(day !== prevDay ? `${time}\n${day}` : time);
    prevDay = day;
  }
  return out;
}

/** The plugin refused the timeline's step (R10: at most 2,000 buckets by a field, 10,000 without). */
export function stepRefusalWords(by: string | undefined): string {
  return by === undefined
    ? 'the range has more bars than the agent counts at once; choose a shorter range'
    : `the agent cannot count this range by ${shortName(by)} in bars this fine; choose a shorter range or count without a breakdown`;
}
