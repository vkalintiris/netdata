// The words of coverage (design 3.3, 3.5, 3.9), one version for the chart, the fields panel and the list's
// search line. "Counting" is about how much of the range is covered; "incomplete" is about what could not
// be counted (issues). The two are never mixed.

import type { PartState } from '../api/parts';
import type { Issue, Window } from '../api/wire';
import { shortName } from './fieldpath';

const nf = new Intl.NumberFormat('en-US');

/** "94,089" */
export const num = (n: number): string => nf.format(n);

/** "1 file", "12 files" */
export function plural(n: number, one: string, many = `${one}s`): string {
  return `${num(n)} ${n === 1 ? one : many}`;
}

const UNITS: [name: string, seconds: number][] = [
  ['day', 86_400],
  ['hour', 3_600],
  ['minute', 60],
  ['second', 1],
];

/** The largest unit of which the span holds at least two (else seconds). */
function unitFor(seconds: number): [string, number] {
  return UNITS.find(([, s]) => seconds >= 2 * s) ?? UNITS[UNITS.length - 1]!;
}

function amount(seconds: number, unit: number): string {
  return (seconds / unit).toLocaleString('en-US', { maximumFractionDigits: 1 });
}

/** "90 days", "6 hours", "1.5 days". */
export function spanWords(seconds: number): string {
  const [name, s] = unitFor(seconds);
  const a = amount(seconds, s);
  return `${a} ${a === '1' ? name : `${name}s`}`;
}

/** Seconds of `window` that `covered` covers. */
export function coveredSeconds(window: Window, covered: Window | null): number {
  if (!covered) return 0;
  return Math.max(0, Math.min(covered.before, window.before) - Math.max(covered.after, window.after));
}

/**
 * "the newest 12 of 90 days"; when less than one unit of the range is covered, a smaller unit: "the newest
 * 5 hours of 90 days". Rounded down, so that it never claims more than is covered.
 */
export function newestWords(window: Window, covered: Window | null): string {
  const span = Math.max(0, window.before - window.after);
  const done = coveredSeconds(window, covered);
  const [name, s] = unitFor(span);
  const all = amount(span, s);
  const whole = `${all} ${all === '1' ? name : `${name}s`}`;
  if (done >= s || done === 0) return `the newest ${num(Math.floor(done / s))} of ${whole}`;
  const [small, ss] = unitFor(Math.max(1, done));
  return `the newest ${plural(Math.floor(done / ss), small)} of ${whole}`;
}

/** "counted the newest 12 of 90 days"; `verb` for other walks ("searched", "listed the fields of"). */
export function coverageWords(window: Window, covered: Window | null, verb = 'counted'): string {
  return `${verb} ${newestWords(window, covered)}`;
}

/** "about 40 s left", "about 3 min left". */
export function leftWords(ms: number): string {
  if (ms < 1000) return 'less than a second left';
  const s = Math.round(ms / 1000);
  if (s < 90) return `about ${s} s left`;
  const m = Math.round(s / 60);
  if (m < 90) return `about ${m} min left`;
  return `about ${Math.round(m / 60)} h left`;
}

const done = (s: PartState) => s.kind === 'complete' || s.kind === 'incomplete';

/** The total: "94,089" when complete, "1,286 in the newest 12 of 90 days" while counting. */
export function totalWords(total: number | null, state: PartState, window: Window, covered: Window | null): string {
  if (total === null) return state.kind === 'failed' ? 'no count' : 'counting…';
  if (done(state)) return num(total);
  return `${num(total)} in ${newestWords(window, covered)}`;
}

export interface ProgressInput {
  state: PartState;
  window: Window;
  covered: Window | null;
  estimateMs: number | null;
  /** Something has been counted already: failures and busy keep saying how much. */
  hasData: boolean;
  /** "counted" by default; "searched" for the list's search for rare rows. */
  verb?: string;
}

/** The line under a part that loads in pieces: "counted the newest 12 of 90 days; about 40 s left". */
export function progressWords({ state, window, covered, estimateMs, hasData, verb = 'counted' }: ProgressInput): string {
  const so = coverageWords(window, covered, verb);
  const left = estimateMs !== null ? `; ${leftWords(estimateMs)}` : '';
  switch (state.kind) {
    case 'idle':
      return '';
    case 'loading':
      return `${verb === 'counted' ? 'counting' : verb} the newest part of the range…`;
    case 'counting':
      if (state.waiting === 'stopped') return `stopped: ${so}${left}`;
      if (state.waiting === 'budget') return `${so}; waiting after 20 s of server time${left}`;
      return `${so}${left}`;
    case 'complete':
    case 'incomplete':
      return `${verb} all ${spanWords(window.before - window.after)}`;
    case 'busy':
      return `waiting: the plugin is busy (attempt ${state.attempt})${hasData ? `; ${so}` : ''}`;
    case 'failed':
      return `failed: ${state.message}${hasData ? `; ${so}` : ''}`;
  }
}

/** One word for the state: "counting" (coverage) is never "incomplete" (issues). */
export function stateWord(state: PartState): string {
  switch (state.kind) {
    case 'counting':
      return state.waiting === 'stopped' ? 'stopped' : state.waiting === 'budget' ? 'waiting' : 'counting';
    default:
      return state.kind;
  }
}

/**
 * An issue in words. `uncounted` issues are about one key: with `key`, those of other keys give `null`
 * (they belong to another section).
 */
export function issueWords(issue: Issue, key: string | null = null): string | null {
  const files = (n: number) => plural(n, 'file');
  switch (issue.kind) {
    case 'source_failed':
      return `${files(issue.files)} could not be read${issue.detail ? ` (${issue.detail})` : ''}`;
    case 'remote_unavailable':
      return `${files(issue.files)} only in remote storage could not be fetched${issue.detail ? ` (${issue.detail})` : ''}`;
    case 'uncounted':
      if (key !== null && issue.key !== key) return null;
      return `${plural(issue.records, 'record')} in ${files(issue.files)} could not be counted by ${shortName(issue.key)}: the field has too many values there`;
    case 'budget':
      return `the walk ended at its time budget${issue.detail ? ` (${issue.detail})` : ''}`;
  }
}
