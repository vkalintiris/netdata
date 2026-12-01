// A local stand-in for a shared action the foundation lacks (`setRange` in `src/state/actions.ts`, also asked
// for by the chart): "widen the range" of an empty answer writes the time feature's `range`, as a history
// step. A relative range stays relative (and live); an absolute one keeps its end.

import { addressStore } from '../../state/store';

export function widenTo(seconds: number): void {
  const s = addressStore();
  const r = s.get().address.range;
  s.set('time', { range: r.kind === 'relative' ? { kind: 'relative', seconds } : { kind: 'absolute', after: r.before - seconds, before: r.before } });
}
