// A condition in the chips' words ("level is at least error"), for names and buttons that quote one.

import type { Condition } from '../../api/wire';
import { describeCondition } from '../../state/query';

export function conditionText(c: Condition): string {
  const w = describeCondition(c);
  const values = w.values.map((v) => (v === null ? 'no value' : v)).join(', ');
  return [w.name, w.verb, values, w.suffix ?? ''].filter((s) => s !== '').join(' ');
}
