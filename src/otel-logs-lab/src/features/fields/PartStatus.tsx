// The state of a part of the panel in words (design 3.9): loading, counting with what is covered, waiting
// for "continue", complete, incomplete with its issues, failed with its message, busy. "Counting" is about
// coverage and "incomplete" about issues: different words.

import type { PartState } from '../../api/parts';
import type { Issue, Window } from '../../api/wire';
import { coverageWords, issueWords, leftWords } from '../../lib/coverage';

export interface StatusView {
  state: PartState;
  window: Window | null;
  covered: Window | null;
  estimateMs: number | null;
  issues: Issue[];
  stop(): void;
  continue(): void;
  retry(): void;
}

const button = 'rounded border border-line px-1.5 leading-5 hover:bg-bg focus-visible:outline-2 focus-visible:outline-accent';

export function PartStatus({
  view,
  issueKey,
  verb = 'counted',
  shared,
  controls = true,
  testid,
}: {
  view: StatusView;
  /** The issues shown are the request's and this key's; `null` shows every issue. */
  issueKey: string | null;
  verb?: string;
  /** What else stops with this part ("also stops the chart"). */
  shared?: string | null;
  /** False for counts held in live mode: their request is gone. */
  controls?: boolean;
  testid: string;
}) {
  const s = view.state;
  const issues = view.issues.map((i) => issueWords(i, issueKey)).filter((w): w is string => w !== null);
  const coverage = view.window ? coverageWords(view.window, view.covered, verb) : null;
  let words: string | null = null;
  let action: { label: string; run: () => void } | null = null;
  switch (s.kind) {
    case 'idle':
      break;
    case 'loading':
      words = 'loading…';
      action = { label: 'Stop', run: view.stop };
      break;
    case 'counting':
      if (s.waiting === 'budget') {
        words = `${coverage ?? verb}; paused after 20 s of server time`;
        action = { label: 'Continue', run: view.continue };
      } else if (s.waiting === 'stopped') {
        words = `${coverage ?? verb}; stopped`;
        action = { label: 'Continue', run: view.continue };
      } else {
        words = `${coverage ?? verb}${view.estimateMs !== null ? `; ${leftWords(view.estimateMs)}` : ''}`;
        action = { label: 'Stop', run: view.stop };
      }
      break;
    case 'complete':
      words = 'complete';
      break;
    case 'incomplete':
      words = 'incomplete';
      break;
    case 'failed':
      words = `failed: ${s.message}`;
      action = { label: 'Retry', run: view.retry };
      break;
    case 'busy':
      words = `waiting: the plugin is busy; asking again (attempt ${s.attempt})`;
      action = { label: 'Stop', run: view.stop };
      break;
  }
  if (words === null && issues.length === 0) return null;
  const sharedNote = action && action.label !== 'Retry' && shared ? shared : null;
  return (
    <div className="flex flex-col gap-0.5 text-xs text-muted" data-testid={testid} data-state={s.kind}>
      {words !== null ? (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5" role={s.kind === 'failed' ? 'alert' : undefined}>
          <span className={s.kind === 'failed' ? 'text-red-700 dark:text-red-300' : undefined}>{words}</span>
          {controls && action ? (
            <button type="button" className={button} onClick={action.run} aria-description={sharedNote ?? undefined}>
              {action.label}
            </button>
          ) : null}
          {controls && sharedNote ? <span>({sharedNote})</span> : null}
        </div>
      ) : null}
      {issues.length > 0 ? (
        <ul className="list-inside list-disc text-amber-800 dark:text-amber-200" aria-label="Issues">
          {issues.map((w, i) => (
            <li key={i}>{w}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
