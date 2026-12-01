// The state of a part in words, with stop, continue and retry: enough to see the foundation work.
// The real wording and layout of these states belong to the features (inventory U36 to U39).

import type { PartState } from '../../api/parts';
import { pauseWords } from '../../lib/coverage';

/** What the line needs; both `useParts` and the stats coordinator's views have it. */
export interface LineView {
  state: PartState;
  coveredFraction: number;
  estimateMs: number | null;
  parts: number;
  cachedParts?: number;
  stop(): void;
  continue(): void;
  retry(): void;
}

function seconds(ms: number) {
  return ms < 1000 ? '<1 s' : `${Math.round(ms / 1000)} s`;
}

export function PartLine({ view, name }: { view: LineView; name: string }) {
  const s = view.state;
  const covered = `${Math.round(view.coveredFraction * 100)}%`;
  let words: string;
  switch (s.kind) {
    case 'idle':
      words = 'nothing asked';
      break;
    case 'loading':
      words = 'loading';
      break;
    case 'counting':
      words =
        s.waiting === 'budget'
          ? `${pauseWords()}; covered ${covered}`
          : s.waiting === 'stopped'
            ? `stopped; covered ${covered}`
            : `counting: covered ${covered}${view.estimateMs !== null ? `, about ${seconds(view.estimateMs)} left` : ''}`;
      break;
    case 'complete':
      words = 'complete';
      break;
    case 'incomplete':
      words = `incomplete: ${s.issues.map((i) => i.kind + ('key' in i ? ` (${i.key})` : '')).join(', ')}`;
      break;
    case 'failed':
      words = `failed: ${s.message}`;
      break;
    case 'busy':
      words = `waiting: the plugin is busy (attempt ${s.attempt})`;
      break;
  }
  const loading = s.kind === 'loading' || (s.kind === 'counting' && s.waiting === null) || s.kind === 'busy';
  const waiting = s.kind === 'counting' && s.waiting !== null;
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs text-muted" data-testid={`${name}-state`} data-state={s.kind} data-waiting={s.kind === 'counting' ? (s.waiting ?? '') : ''}>
      <span>{words}</span>
      <span>
        · {view.parts} part{view.parts === 1 ? '' : 's'}
        {view.cachedParts ? ` (${view.cachedParts} from cache)` : ''}
      </span>
      {loading ? (
        <button type="button" className="rounded border border-line px-1" onClick={view.stop}>
          Stop
        </button>
      ) : null}
      {waiting ? (
        <button type="button" className="rounded border border-line px-1" onClick={view.continue}>
          Continue
        </button>
      ) : null}
      {s.kind === 'failed' ? (
        <button type="button" className="rounded border border-line px-1" onClick={view.retry}>
          Retry
        </button>
      ) : null}
    </div>
  );
}
