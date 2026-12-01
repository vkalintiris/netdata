// A local stand-in for a shared action the foundation lacks (reported in L1-record.md): "logs of this
// trace" writes the query and the range, which the query bar and the time feature own. It belongs in
// `src/state/actions.ts`, written as one history step; the store writes one owner per call, so here it
// takes two steps.

import type { Condition, Window } from '../../api/wire';
import { addressStore } from '../../state/store';

export function showTraceLogs(where: Condition[], window: Window): void {
  const s = addressStore();
  s.set('query', { w: where, q: '' });
  s.set('time', { range: { kind: 'absolute', after: window.after, before: window.before } });
}
