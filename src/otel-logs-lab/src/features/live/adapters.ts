// What live mode reads from shared pieces, behind small adapters so that a change there is a few lines here.

import { listHandle } from '../list';
import { rowsStore } from '../../state/rows';
import type { Condition } from '../../api/wire';
import type { LiveList } from './poller';

/** The list as the poller sees it: `listHandle` for its state and merging rows, the store for what is held. */
export const pageList: LiveList = {
  current: () => listHandle.current(),
  loaded: (key) => {
    const s = rowsStore().get();
    return s.key === key ? s.rows : null;
  },
  add: (rows) => listHandle.add(rows),
  replaceHead: (rows) => listHandle.replaceHead(rows),
  goToHead: () => listHandle.goToHead(),
  subscribe: (l) => {
    // The store publishes a render after `listHandle` notifies; the poller seeds from the store.
    const a = listHandle.subscribe(l);
    const b = rowsStore().subscribe(l);
    return () => {
      a();
      b();
    };
  },
};

const SERVICE_KEYS = new Set(['resource.attributes.service.name', 'resource.attributes.service.namespace']);

/** A condition that chooses files by service: the plugin then reads only those streams' newest records. */
export function hasServiceCondition(where: readonly Condition[]): boolean {
  return where.some((c) => SERVICE_KEYS.has(c.key) && c.op === 'in' && c.values.some((v) => v !== null));
}
