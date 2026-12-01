// The chart's words (design 3.3, 3.9): the total, the line under the chart, the issues, a bar's time span.
// "Counting" is about coverage (how much of the range is counted); "incomplete" is about issues (what could
// not be counted). The two are never mixed.

import type { PartState } from '../../api/parts';
import type { Issue, Seconds, Window } from '../../api/wire';
import { shortName } from '../../lib/fieldpath';
import { civil, formatSeconds, zoneLabel, type Zone } from '../../lib/time';

const UNITS: [name: string, seconds: number][] = [
  ['day', 86_400],
  ['hour', 3_600],
  ['minute', 60],
  ['second', 1],
];

export const number = (n: number) => n.toLocaleString('en-US');

function plural(n: number, unit: string): string {
  return n === 1 ? unit : `${unit}s`;
}

/** The largest unit of which the span holds at least two (or one second). */
function unitFor(seconds: number): [string, number] {
  return UNITS.find(([, s]) => seconds >= 2 * s) ?? UNITS[UNITS.length - 1]!;
}

function amount(seconds: number, unit: number): string {
  return (seconds / unit).toLocaleString('en-US', { maximumFractionDigits: 1 });
}

/** "90 days", "6 hours", "90 minutes". */
export function spanWords(seconds: number): string {
  const [name, s] = unitFor(seconds);
  const a = amount(seconds, s);
  return `${a} ${a === '1' ? name : `${name}s`}`;
}

/**
 * "the newest 12 of 90 days"; when less than one unit of the range is counted, a smaller unit: "the newest
 * 5 hours of 90 days". Rounded down, so that it never claims more than is counted.
 */
export function newestWords(covered: number, span: number): string {
  const [name, s] = unitFor(span);
  const all = amount(span, s);
  if (covered >= s) {
    const n = Math.floor(covered / s);
    return `the newest ${number(n)} of ${all} ${all === '1' ? name : `${name}s`}`;
  }
  const [small, ss] = unitFor(Math.max(1, covered));
  const n = Math.floor(covered / ss);
  return `the newest ${number(n)} ${plural(n, small)} of ${all} ${all === '1' ? name : `${name}s`}`;
}

/** Seconds of the window counted so far (the parts cover the window from its newest end). */
export function coveredSeconds(covered: Window | null): number {
  return covered ? Math.max(0, covered.before - covered.after) : 0;
}

export function estimateWords(ms: number): string {
  if (ms < 1000) return 'less than a second left';
  const s = Math.round(ms / 1000);
  if (s < 90) return `about ${s} s left`;
  const m = Math.round(s / 60);
  if (m < 90) return `about ${m} min left`;
  return `about ${Math.round(m / 60)} h left`;
}

const done = (s: PartState) => s.kind === 'complete' || s.kind === 'incomplete';

/** The total: "94,089" when complete, "1,286 in the newest 12 of 90 days" while counting. */
export function totalWords(total: number | null, state: PartState, covered: Window | null, window: Window): string {
  if (total === null) return state.kind === 'failed' ? 'no count' : 'counting…';
  if (done(state)) return number(total);
  return `${number(total)} in ${newestWords(coveredSeconds(covered), window.before - window.after)}`;
}

export interface LineInput {
  state: PartState;
  covered: Window | null;
  window: Window;
  estimateMs: number | null;
  hasData: boolean;
}

/** The line under the chart; the buttons it needs are chosen from the state by the caller. */
export function coverageWords({ state, covered, window, estimateMs, hasData }: LineInput): string {
  const span = window.before - window.after;
  const counted = `counted ${newestWords(coveredSeconds(covered), span)}`;
  const left = estimateMs !== null ? `; ${estimateWords(estimateMs)}` : '';
  switch (state.kind) {
    case 'idle':
      return '';
    case 'loading':
      return 'counting the newest part of the range…';
    case 'counting':
      if (state.waiting === 'stopped') return `stopped: ${counted}${left}`;
      if (state.waiting === 'budget') return `${counted}; waiting after 20 s of server time${left}`;
      return `${counted}${left}`;
    case 'complete':
    case 'incomplete':
      return `counted all ${spanWords(span)}`;
    case 'busy':
      return `waiting: the plugin is busy (attempt ${state.attempt})${hasData ? `; ${counted}` : ''}`;
    case 'failed':
      return `failed: ${state.message}${hasData ? `; ${counted}` : ''}`;
  }
}

/** Each issue in words. `uncounted` issues of other keys belong to the fields panel and are left out. */
export function issueWords(issues: readonly Issue[], by: string | undefined): string[] {
  const out: string[] = [];
  const files = (n: number) => `${number(n)} ${plural(n, 'file')}`;
  for (const i of issues) {
    switch (i.kind) {
      case 'source_failed':
        out.push(`${files(i.files)} could not be read${i.detail ? ` (${i.detail})` : ''}`);
        break;
      case 'remote_unavailable':
        out.push(`${files(i.files)} only in remote storage could not be fetched${i.detail ? ` (${i.detail})` : ''}`);
        break;
      case 'uncounted':
        if (i.key === by)
          out.push(`${number(i.records)} ${plural(i.records, 'record')} in ${files(i.files)} could not be counted by ${shortName(i.key)} (the series "not counted")`);
        break;
      case 'budget':
        out.push(`the count ended early${i.detail ? ` (${i.detail})` : ''}`);
        break;
    }
  }
  return out;
}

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
