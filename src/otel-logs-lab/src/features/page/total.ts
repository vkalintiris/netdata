// A local stand-in for `useQuestionTotal` (`src/state/stats.ts`), which hands React a new snapshot on every
// read while the total has no view yet (`total()` builds a new `state` object, and the hook compares `state`
// by identity). React then warns "the result of getSnapshot should be cached" on each load, and switching
// to the services view loops until the page goes blank. This reads the same `total()`, keeps the previous
// snapshot while nothing in it changed (`state` compared by its kind), and registers the same total key.

import { useEffect, useRef, useSyncExternalStore } from 'react';
import { questionKeyOf, useStatsCoordinator, type QuestionTotal } from '../../state/stats';
import { useQuery } from '../../state/query';

/** The coordinator's key for the total (`TOTAL` in `stats.ts`, not exported). */
const TOTAL_KEY = JSON.stringify(['T']);

const same = (a: QuestionTotal, b: QuestionTotal) =>
  a.question === b.question && a.total === b.total && a.state.kind === b.state.kind && a.window === b.window && a.covered === b.covered && a.done === b.done;

export function useStableQuestionTotal(): QuestionTotal {
  const c = useStatsCoordinator();
  useEffect(() => c.registerKey(TOTAL_KEY), [c]);
  const question = questionKeyOf(useQuery());
  const cache = useRef<QuestionTotal | null>(null);
  const read = () => {
    const t = c.total();
    if (cache.current && same(cache.current, t)) return cache.current;
    cache.current = t;
    return t;
  };
  const t = useSyncExternalStore(c.subscribe, read, read);
  return t.question === question ? t : { question, state: { kind: 'loading' }, total: null, window: null, covered: null, done: false, issues: [], afterList: false };
}
