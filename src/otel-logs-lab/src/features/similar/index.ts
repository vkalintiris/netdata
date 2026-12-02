// Similar lines (design 3.11, inventory U44): a button in the bar's `tools` area that opens a view over the
// list (`lv=similar`), which groups the loaded lines by pattern.

import type { SlotContribution } from '../../app/slots';
import { SIMILAR_VIEW, SimilarButton } from './SimilarButton';
import { SimilarView } from './SimilarView';

export const slots: SlotContribution[] = [
  { slot: 'tools', order: 40, Component: SimilarButton },
  { slot: 'listview', order: 20, Component: SimilarView, view: SIMILAR_VIEW },
];
