// The line under a part that loads in pieces, in the page's shared words (`lib/coverage.ts`), with stop,
// continue and retry, and the issues apart: "counting" is about coverage, "incomplete" about issues.

import type { PartState } from '../../api/parts';
import type { Issue, Window } from '../../api/wire';
import { issueWords, progressWords } from '../../lib/coverage';

export interface ProgressView {
  state: PartState;
  covered: Window | null;
  estimateMs: number | null;
  issues: Issue[];
  stop(): void;
  continue(): void;
  retry(): void;
}

export function Progress({
  view,
  window,
  hasData,
  issueKey,
  testid,
  shared,
  label,
  except,
  controls = true,
}: {
  view: ProgressView;
  window: Window;
  hasData: boolean;
  issueKey: string;
  testid: string;
  shared?: string | null;
  /** Names the count when a part has two ("Errors:"). */
  label?: string;
  /** Issue lines already said by another count's line. */
  except?: readonly ProgressView[];
  /** False when another line's buttons act on this count too. */
  controls?: boolean;
}) {
  const s = view.state;
  const running = s.kind === 'loading' || s.kind === 'busy' || (s.kind === 'counting' && s.waiting === null);
  const waiting = s.kind === 'counting' && s.waiting !== null;
  const said = new Set(except?.flatMap((o) => wordsOf(o, issueKey)) ?? []);
  const issues = wordsOf(view, issueKey).filter((x) => !said.has(x));
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 text-xs text-muted" data-testid={testid} data-state={s.kind} data-waiting={s.kind === 'counting' ? (s.waiting ?? '') : ''}>
        {label ? <span className="font-semibold">{label}</span> : null}
        <span>{progressWords({ state: s, window, covered: view.covered, estimateMs: view.estimateMs, hasData })}</span>
        {controls && running ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={view.stop}>
            Stop
          </button>
        ) : null}
        {controls && waiting ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={view.continue}>
            Continue
          </button>
        ) : null}
        {controls && s.kind === 'failed' ? (
          <button type="button" className="rounded border border-line px-1 text-fg" onClick={view.retry}>
            Retry
          </button>
        ) : null}
        {shared && (running || waiting) ? <span>{shared}</span> : null}
      </div>
      {issues.length > 0 ? (
        <ul className="text-xs text-amber-800 dark:text-amber-300" data-testid={`${testid}-issues`} aria-label="Incomplete">
          {issues.map((i) => (
            <li key={i}>incomplete: {i}</li>
          ))}
        </ul>
      ) : null}
    </>
  );
}

function wordsOf(view: ProgressView, issueKey: string): string[] {
  return view.issues.map((i) => issueWords(i, issueKey)).filter((x): x is string => x !== null);
}
