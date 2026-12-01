// The page's own features (design 3.7, 3.9, 3.10; inventory U29 to U31, U37 to U42): copy link, saved
// searches, the connection's message, the explanation of empty answers, the keyboard and its sheet, the
// polite live region and the density of the list. It fills the end of the `bar` slot.
//
// For other features:
// - `useDensity()` (or `data-density` on <html>): the list's density, `comfortable` or `compact`.
// - `announce(text)`: a polite announcement that never moves the focus.
// - `registerShortcut({ keys, label, scope })`: lists a feature's keys in the sheet under `?`.
// - `connectionMonitor().report({ op, failure })`: where the client should report each call's outcome.

import type { SlotContribution } from '../../app/slots';
import { PageBar } from './PageBar';

export const slots: SlotContribution[] = [{ slot: 'bar', order: 90, Component: PageBar }];

export { announce } from './announce';
export { useDensity, type Density } from './density';
export { registerShortcut, type Shortcut } from './shortcuts';
export { connectionMonitor, type CallReport } from './connection';
