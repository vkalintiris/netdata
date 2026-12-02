// The state of a part of the panel in words (design 3.9): loading, counting with what is covered, waiting
// for "continue", complete, incomplete with its issues, failed with its message, busy. "Counting" is about
// coverage and "incomplete" about issues: different words.

import type { PartState } from '../../api/parts';
import type { Issue, Window } from '../../api/wire';
import { AFTER_LIST_WORDS, pauseWords, progressWords, scopedIssueWords, type IssueScope } from '../../lib/coverage';

export interface StatusView {
  state: PartState;
  window: Window | null;
  covered: Window | null;
  estimateMs: number | null;
  issues: Issue[];
  /** The count waits until the list's search rests (free text in the question). */
  afterList?: boolean;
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
  ownUncounted = true,
  scope = 'counted',
  saidElsewhere = [],
  quietWhenDone = false,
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
  /** False where the caller words the uncounted records of `issueKey` itself (an opened field). */
  ownUncounted?: boolean;
  /** What the issues are about, said in front of each: the counted range, or the files read for names. */
  scope?: IssueScope;
  /** Issues another part of the page already says in the same words (the chart's line): not repeated here. */
  saidElsewhere?: readonly Issue[];
  /** No "complete" word: the caller says beside it that the result is cut, and "complete" would contradict it. */
  quietWhenDone?: boolean;
  testid: string;
}) {
  const s = view.state;
  const said = new Set<string>();
  for (const i of saidElsewhere) {
    const w = scopedIssueWords(i, scope);
    if (w !== null) said.add(w);
  }
  const issues: string[] = [];
  for (const i of view.issues) {
    if (!ownUncounted && i.kind === 'uncounted') continue;
    const w = scopedIssueWords(i, scope, issueKey);
    if (w !== null && !said.has(w)) issues.push(w);
  }
  // The page's one wording of a walk in parts (the chart says the same), when the window is known.
  const progress = view.window
    ? progressWords({ state: s, window: view.window, covered: view.covered, estimateMs: view.estimateMs, hasData: view.covered !== null, verb })
    : null;
  let words: string | null = null;
  let action: { label: string; run: () => void } | null = null;
  switch (s.kind) {
    case 'idle':
      break;
    case 'loading':
      if (view.afterList) {
        words = AFTER_LIST_WORDS;
        break;
      }
      words = verb === 'counted' && progress ? progress : 'loading…';
      action = { label: 'Stop', run: view.stop };
      break;
    case 'counting':
      words = progress ?? (s.waiting === 'budget' ? pauseWords(verb) : s.waiting === 'stopped' ? 'stopped' : verb);
      action = s.waiting !== null ? { label: 'Continue', run: view.continue } : { label: 'Stop', run: view.stop };
      break;
    case 'complete':
      words = quietWhenDone ? null : 'complete';
      break;
    case 'incomplete':
      words = 'incomplete';
      break;
    case 'failed':
      words = progress ?? `failed: ${s.message}`;
      action = { label: 'Retry', run: view.retry };
      break;
    case 'busy':
      words = progress ?? `waiting: the plugin is busy (attempt ${s.attempt})`;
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
