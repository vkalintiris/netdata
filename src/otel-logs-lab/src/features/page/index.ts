// The page's own features (design 3.7, 3.9, 3.10; inventory U29 to U31, U37 to U42): copy link, saved
// searches, the density of the list and the shortcut sheet in the bar's `tools` area; the connection's line,
// the explanation of empty answers, the page's keys and its dialogs in the `notice` slot.
//
// For other features: `useDensity()` (or `data-density` on <html>) gives the list's density, `comfortable`
// or `compact`.

import type { SlotContribution } from '../../app/slots';
import { PageNotices, PageTools } from './PageBar';

export const slots: SlotContribution[] = [
  { slot: 'tools', order: 90, Component: PageTools },
  { slot: 'notice', order: 0, Component: PageNotices },
];

export { useDensity, type Density } from './density';
