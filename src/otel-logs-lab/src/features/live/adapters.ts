// What live mode reads from shared pieces, behind small adapters so that a change there is a few lines here.

import { listHandle } from '../list';
import { rowsStore } from '../../state/rows';
import { liveFreeze } from '../../state/live';
import type { Condition } from '../../api/wire';
import type { LiveList } from './poller';

/** The list as the poller sees it: `listHandle` for the head and adding rows, the store for what is held. */
export const pageList: LiveList = {
  current: () => listHandle.current(),
  loaded: (key) => {
    const s = rowsStore().get();
    return s.key === key ? s.rows : null;
  },
  holds: (id) => rowsStore().indexOf(id) !== null,
  addAtHead: (rows) => listHandle.addAtHead(rows),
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

/**
 * The opened fields' counts are frozen while live (3.8). The fields panel still reads its own local copy
 * (`features/fields/frozen.ts`); once it reads `state/live.ts`, this takes effect there with no change here.
 */
export function freezeFields(at: number | null): void {
  liveFreeze.set(at);
}

const SERVICE_KEYS = new Set(['resource.attributes.service.name', 'resource.attributes.service.namespace']);

/** A condition that chooses files by service: the plugin then reads only those streams' newest records. */
export function hasServiceCondition(where: readonly Condition[]): boolean {
  return where.some((c) => SERVICE_KEYS.has(c.key) && c.op === 'in' && c.values.some((v) => v !== null));
}
