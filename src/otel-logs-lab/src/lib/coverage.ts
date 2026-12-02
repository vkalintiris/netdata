// The words of coverage (design 3.3, 3.5, 3.9), one version for the chart, the fields panel and the list's
// search line. "Counting" is about how much of the range is covered; "incomplete" is about what could not
// be counted (issues). The two are never mixed.

import { bytesText } from './number';
import type { PartState } from '../api/parts';
import type { Issue, Window } from '../api/wire';
import { shortName } from './fieldpath';

const nf = new Intl.NumberFormat('en-US');

/** "94,089" */
export const num = (n: number): string => nf.format(n);

/** "1 row", "2 rows", "1,286 records": a count with its noun, singular for one. The one plural helper. */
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

/**
 * The 20-second rule in a user's words, beside a Continue button: "paused after 20 s of work on the agent;
 * Continue counts the rest". `verb` is the walk's ("counted", "searched").
 */
export function pauseWords(verb = 'counted'): string {
  const rest = verb === 'counted' ? 'counts the rest' : verb === 'searched' ? 'searches further' : 'goes on';
  return `paused after 20 s of work on the agent; Continue ${rest}`;
}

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
  /** The count waits until the list's search rests (free text in the question; `state/stats.ts`). */
  afterList?: boolean;
}

/** The line of a count that waits for the list's search (free text in the question). */
export const AFTER_LIST_WORDS = 'Counting after the list';

/** The line under a part that loads in pieces: "counted the newest 12 of 90 days; about 40 s left". */
export function progressWords({ state, window, covered, estimateMs, hasData, verb = 'counted', afterList = false }: ProgressInput): string {
  if (afterList && state.kind === 'loading') return AFTER_LIST_WORDS;
  const so = coverageWords(window, covered, verb);
  const left = estimateMs !== null ? `; ${leftWords(estimateMs)}` : '';
  switch (state.kind) {
    case 'idle':
      return '';
    case 'loading':
      return `${verb === 'counted' ? 'counting' : verb} the newest part of the range…`;
    case 'counting':
      if (state.waiting === 'stopped') return `stopped: ${so}${left}`;
      if (state.waiting === 'budget') return `${so}; ${pauseWords(verb)}${estimateMs !== null ? `, ${leftWords(estimateMs)}` : ''}`;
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
      return state.waiting === 'stopped' ? 'stopped' : state.waiting === 'budget' ? 'paused' : 'counting';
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
    case 'remote_unavailable': {
      const reason = remoteReason(issue.detail);
      // No file counted: the list of the files in remote storage could not be read at all.
      if (issue.files === 0) return `the files in remote storage could not be listed${reason ? `: ${reason}` : ''}`;
      return `${files(issue.files)} only in remote storage could not be fetched${reason ? `: ${reason}` : ''}`;
    }
    case 'uncounted':
      if (key !== null && issue.key !== key) return null;
      // Over several calls the plugin's file numbers are per call, and the page keeps the largest: a lower
      // bound.
      return `${plural(issue.records, 'record')} in at least ${files(issue.files)} could not be counted by ${shortName(issue.key)}: the field has too many values there`;
    case 'budget':
      // The plugin's detail ("the walk stopped at its budget; `next` continues it") only repeats this.
      return 'the walk ended at its time budget';
    case 'anchor_gone':
      return 'the record the list started from no longer exists; the list continues from its place';
    case 'too_large':
      return tooLargeWords(issue.bytes);
  }
}

/** A record the plugin cannot answer even with every value cut (R11): asking again gives the same. */
export function tooLargeWords(bytes: number): string {
  return `the record is too large to show: it takes ${bytesText(bytes)}, more than the agent sends for one record`;
}

/**
 * Why files in remote storage were not read, in words that do not repeat "could not be fetched". The plugin's
 * details as built (`otel-ledger` `ops/fileset.rs`, `ops/handler.rs`), the first of several with
 * "(and N more)"; an unknown one is shown as it came, a known one that only repeats the page's words not at all.
 */
export function remoteReason(detail: string | undefined): string | null {
  if (!detail) return null;
  const first = detail.replace(/ \(and \d+ more\)$/, '');
  if (first.startsWith('files in remote storage are not fetched')) return 'this kind of request does not fetch such files';
  if (first.startsWith('remote storage is not enabled')) return 'remote storage is not set up on this agent';
  if (first.includes('exceed the read cache')) return "the remote files of this request are larger than the agent's read cache";
  if (first.includes('catalog(s) of remote files could not be read')) return null;
  return detail;
}

/**
 * Why one record cannot be shown (`record` answered with issues): its file exists but cannot be read now.
 * Not "gone": the words invite a retry.
 */
export function unreadableWords(issues: readonly Issue[]): string {
  const details: string[] = [];
  for (const i of issues) {
    const d = i.kind === 'source_failed' ? i.detail : i.kind === 'remote_unavailable' ? remoteReason(i.detail) : null;
    if (d) details.push(d);
  }
  const remote = issues.some((i) => i.kind === 'remote_unavailable');
  const what = remote ? 'The file that holds this record is in remote storage and could not be fetched' : 'The file that holds this record could not be read';
  return `${what}${details.length > 0 ? ` (${details.join('; ')})` : ''}. It still exists: try again in a moment.`;
}

/** What a set of issues is about: the files of the counted range, or the files a walk has read so far. */
export type IssueScope = 'counted' | 'listed' | 'names' | 'downloaded';

const SCOPE_WORDS: Record<IssueScope, string> = {
  counted: 'In the counted range',
  listed: 'Among the files the list has read',
  names: 'Among the files read for the field names',
  downloaded: 'Among the files the download has read',
};

/**
 * An issue line that names what it covers: "In the counted range: 13 files only in remote storage could not
 * be fetched", "Among the files the list has read: 1 file …". Two features reporting different numbers then
 * say why. `null` for an issue about another section's key.
 */
export function scopedIssueWords(issue: Issue, scope: IssueScope, key: string | null = null): string | null {
  const w = issueWords(issue, key);
  return w === null ? null : `${SCOPE_WORDS[scope]}: ${w}`;
}

/** The issues of a scope as lines, in order, the ones about other keys left out. */
export function scopedIssueLines(issues: readonly Issue[], scope: IssueScope, key: string | null = null): string[] {
  const out: string[] = [];
  for (const i of issues) {
    const w = scopedIssueWords(i, scope, key);
    if (w !== null) out.push(w);
  }
  return out;
}
