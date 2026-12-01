// Local adapter: "go to time" writes the list's `anchor`, which the list owns. `state/actions.ts` has no
// named action for it yet; this belongs there (as `openListAt(anchor)`) and is kept here meanwhile.

import { addressStore } from '../../state/store';

export function openListAt(anchor: string): void {
  addressStore().set('list', { anchor });
}
