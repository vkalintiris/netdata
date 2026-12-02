// A local stand-in for a shared action the foundation lacks (reported in the turn's report): opening the view
// around a record writes `lv` (the frame's) and `around` (ours) together, and must be one history step so
// that Back returns to the list as it was. `openListView` and `useOwnParams` write one owner each, and each
// write of an opening parameter from none adds a step, so here the two go through `setMany`.

import { addressStore } from '../../state/store';
import { AROUND_VIEW, aroundParam as aroundValue } from '../../state/actions';

/**
 * Opens the view around `centre` with `source`. `closePanel` (narrow windows, where the panel would cover
 * the view) closes the record in the same step.
 */
export function openAroundView(source: string, centre: string, closePanel = false): void {
  addressStore().setMany({ frame: { lv: AROUND_VIEW }, record: { around: aroundValue(source, centre), ...(closePanel ? { rec: null } : {}) } });
}

/** Back to the list: goes back when the step on top is the one that opened the view (the store's rule). */
export function closeAroundView(): void {
  addressStore().setMany({ frame: { lv: null }, record: { around: null } });
}
